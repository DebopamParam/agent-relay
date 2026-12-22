//! The app's work, in-process: joining, the first-run preview, and one [`Session`] of
//! relay-core (sharing and the local proxy) on the app's tokio runtime. The window and tray
//! only read [`Engine::view`] and call the methods here; nothing in this file knows about
//! Tauri.

use crate::circle::{self, Glance, Mode};
use crate::config::{self, Device, Paths};
use crate::donor::{Donor, Logins};
use crate::home::Home;
use crate::link::{Fatal, Link};
use crate::logic::{self, Shares};
use crate::login_finder::{self, Candidate, Folder};
use crate::session::{Options, Session, StartError};
use crate::stamp::Cache;
use crate::{account, join, launch, usage};
use policy::{Owner, Provider, Window};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// Default update server for official builds. Forks can override this at compile time via
/// `RELAY_DEFAULT_UPDATE_URL` without editing source code.
pub const DEFAULT_UPDATE_URL: &str = match option_env!("RELAY_DEFAULT_UPDATE_URL") {
    Some(url) if !url.is_empty() => url,
    _ => "https://agent-relay.debopamchowdhury.com",
};

/// Where the desktop app checks for signed updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateSource {
    /// Official signed releases (`DEFAULT_UPDATE_URL`), works for both Gateway and Private Circles.
    #[default]
    Official,
    /// The gateway this computer joined (`<gateway>/v2/update/...`).
    Gateway,
    /// A user-configured HTTPS update server.
    Custom,
    /// Manual updates only; no automatic or button update checks.
    Off,
}

impl UpdateSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::Gateway => "gateway",
            Self::Custom => "custom",
            Self::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "official" => Some(Self::Official),
            "gateway" => Some(Self::Gateway),
            "custom" => Some(Self::Custom),
            "off" | "none" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Which saved connection profile is currently active in this app home.
/// Strictly one connection (Team Gateway OR one Private Circle, OR Paused) runs at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActiveConnection {
    /// Legacy single-profile automatic selection (Gateway if only device.json, Circle if only circle.json).
    #[default]
    Auto,
    /// Team Gateway is active; saved Private Circles stay stopped.
    Gateway,
    /// A Private Circle (`active_circle`) is active; any saved Team Gateway stays stopped.
    Circle,
    /// All saved connections are paused without removing their saved state.
    Paused,
}

impl ActiveConnection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gateway => "gateway",
            Self::Circle => "circle",
            Self::Paused => "paused",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "gateway" | "relay" => Some(Self::Gateway),
            "circle" => Some(Self::Circle),
            "pause" | "paused" | "none" | "off" => Some(Self::Paused),
            _ => None,
        }
    }
}

/// Validates and normalizes an update server base URL (HTTPS required, except loopback HTTP for
/// local tests). Rejects whitespace, control chars, query/fragment, and embedded credentials.
pub fn clean_update_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Enter an https:// update server URL.".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("Update URL cannot contain spaces or control characters.".into());
    }
    let rest = if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        let host = r.split('/').next().unwrap_or("");
        if !(host == "127.0.0.1"
            || host.starts_with("127.0.0.1:")
            || host == "localhost"
            || host.starts_with("localhost:"))
        {
            return Err("Custom update servers must use https://.".into());
        }
        r
    } else {
        return Err("Custom update servers must start with https://.".into());
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty()
        || authority.contains('@')
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return Err("Enter a plain https:// host (with an optional path), without credentials or query parameters.".into());
    }
    Ok(trimmed.to_string())
}

/// Per-gateway metadata for additional saved Team Gateway profiles (`id != "default"`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GatewayProfileMeta {
    #[serde(default)]
    pub started: bool,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub hosted: std::collections::BTreeMap<String, crate::hosted::Consent>,
}

/// `app.json` in the app home: what the app itself remembers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppFile {
    /// First run finished: Start was pressed.
    #[serde(default)]
    pub started: bool,
    #[serde(default)]
    pub hosted: std::collections::BTreeMap<String, crate::hosted::Consent>,
    /// Renew a shared login near its expiry. On by default (spike a).
    #[serde(default = "yes")]
    pub keep_fresh: bool,
    /// The name this computer joined as.
    #[serde(default)]
    pub name: String,
    /// The person installed the relay command. On Windows the app puts its folder back on the
    /// PATH at launch when an uninstall took it off (a reinstall uninstalls first).
    #[serde(default)]
    pub relay_command: bool,
    #[serde(default)]
    pub disabled_defaults: Vec<Provider>,
    #[serde(default)]
    pub shared_folders: Vec<Folder>,
    #[serde(default)]
    pub added_folders: Vec<Folder>,
    #[serde(default)]
    pub update_source: UpdateSource,
    #[serde(default)]
    pub update_url: String,
    /// Private Circle was running when the app last closed or updated, so resume it at boot.
    #[serde(default)]
    pub circle_started: bool,
    /// Which saved connection profile is currently active (strictly one at a time, or paused).
    #[serde(default)]
    pub active_connection: ActiveConnection,
    /// Which saved Private Circle profile is active (`"default"` for `<home>/circle.json`,
    /// or a profile id under `<home>/circles/<id>/`).
    #[serde(default)]
    pub active_circle: String,
    /// Which saved Team Gateway profile is active (`"default"` for `<home>/device.json`,
    /// or a profile id under `<home>/gateways/<id>/`).
    #[serde(default)]
    pub active_gateway: String,
    /// Per-gateway metadata (`started`, `name`, `hosted`) for additional saved gateways.
    #[serde(default)]
    pub gateway_profiles: std::collections::BTreeMap<String, GatewayProfileMeta>,
    /// Saved remote owner-control links for Gateway-direct grants that were not confirmed wiped
    /// before this computer left the gateway offline.
    #[serde(default)]
    pub pending_revocations: Vec<crate::hosted::PendingRevocation>,
    /// Remembered default display name for Private Circles (pre-fills create/join/name prompts).
    #[serde(default)]
    pub my_name: String,
}

impl AppFile {
    pub fn gw_started(&self, id: &str) -> bool {
        if id.is_empty() || id == "default" {
            self.started
        } else {
            self.gateway_profiles.get(id).is_some_and(|m| m.started)
        }
    }

    pub fn set_gw_started(&mut self, id: &str, started: bool) {
        if id.is_empty() || id == "default" {
            self.started = started;
        } else {
            self.gateway_profiles.entry(id.into()).or_default().started = started;
        }
    }

    pub fn gw_name(&self, id: &str) -> &str {
        if id.is_empty() || id == "default" {
            &self.name
        } else {
            self.gateway_profiles
                .get(id)
                .map(|m| m.name.as_str())
                .unwrap_or("")
        }
    }

    pub fn set_gw_name(&mut self, id: &str, name: String) {
        if id.is_empty() || id == "default" {
            self.name = name;
        } else {
            self.gateway_profiles.entry(id.into()).or_default().name = name;
        }
    }

    pub fn gw_hosted(
        &self,
        id: &str,
    ) -> &std::collections::BTreeMap<String, crate::hosted::Consent> {
        static EMPTY: std::sync::OnceLock<
            std::collections::BTreeMap<String, crate::hosted::Consent>,
        > = std::sync::OnceLock::new();
        if id.is_empty() || id == "default" {
            &self.hosted
        } else {
            self.gateway_profiles
                .get(id)
                .map(|m| &m.hosted)
                .unwrap_or_else(|| EMPTY.get_or_init(Default::default))
        }
    }

    pub fn gw_hosted_mut(
        &mut self,
        id: &str,
    ) -> &mut std::collections::BTreeMap<String, crate::hosted::Consent> {
        if id.is_empty() || id == "default" {
            &mut self.hosted
        } else {
            &mut self.gateway_profiles.entry(id.into()).or_default().hosted
        }
    }

    /// The login folders the person chose, shared or only listed.
    pub(crate) fn folders(&self) -> Vec<Folder> {
        self.shared_folders
            .iter()
            .chain(&self.added_folders)
            .cloned()
            .collect()
    }

    pub fn clear_gw_meta(&mut self, id: &str) {
        if id.is_empty() || id == "default" {
            self.started = false;
            self.name.clear();
            self.hosted.clear();
        } else {
            self.gateway_profiles.remove(id);
        }
    }
}

fn yes() -> bool {
    true
}

impl Default for AppFile {
    fn default() -> AppFile {
        AppFile {
            started: false,
            hosted: Default::default(),
            keep_fresh: true,
            name: String::new(),
            relay_command: false,
            disabled_defaults: Vec::new(),
            shared_folders: Vec::new(),
            added_folders: Vec::new(),
            update_source: UpdateSource::Official,
            update_url: String::new(),
            circle_started: false,
            active_connection: ActiveConnection::Auto,
            active_circle: String::new(),
            active_gateway: String::new(),
            gateway_profiles: Default::default(),
            pending_revocations: Vec::new(),
            my_name: String::new(),
        }
    }
}

#[derive(Default)]
struct St {
    /// An invite that arrived by deep link before this computer joined.
    hint: Option<String>,
    /// Links already offered.
    seen: Vec<String>,
    joining: bool,
    join_gen: u64,
    join_abort: Option<tokio::task::AbortHandle>,
    join_error: Option<String>,
    /// One line for the person, such as "This computer already joined".
    notice: Option<String>,
    /// The link of first run: welcome only (the admin's shares), no sharing yet.
    preview: Option<Arc<Link>>,
    session: Option<Session>,
    starting: bool,
    start_error: Option<String>,
    proxy_error: Option<String>,
    /// The admin's shares from the last welcome, kept while the gateway is away.
    admin_seen: Shares,
    /// Last probed snapshot of an externally running CLI-owned Circle (`port`, view).
    external_circle: Option<(u16, Value)>,
    /// Error from automatically resuming a saved Circle at boot.
    circle_boot_error: Option<String>,
}

pub struct Engine {
    pub(crate) circle_service: tokio::sync::Mutex<Option<crate::circle::Service>>,
    pub paths: Paths,
    st: Mutex<St>,
    settings_change: tokio::sync::Mutex<()>,
    /// Something the tray should look at now.
    pub changed: Notify,
}

/// Changes `app.json`: reads it, applies `change` and writes it back, with `app.lock` held, so
/// the app, the tray and a `relay` command at the same time never undo each other. A damaged
/// file is moved aside and the change made to the defaults, which start nothing. `change` must
/// be quick and must not itself call this.
pub fn update_app_file<T>(
    paths: &Paths,
    change: impl FnOnce(&mut AppFile) -> Result<T, String>,
) -> Result<T, String> {
    let failed = |e: std::io::Error| format!("Cannot save the app's settings: {}", e.kind());
    let lock = config::lock_file(&paths.home.join("app.lock")).map_err(failed)?;
    lock.lock().map_err(failed)?;
    let path = paths.home.join("app.json");
    let (mut f, before) = match config::read_state::<AppFile>(&path) {
        Ok(Some(f)) => {
            let before = serde_json::to_value(&f).ok();
            (f, before)
        }
        Ok(None) => (AppFile::default(), None),
        Err(config::BadFile::Corrupt) => {
            config::quarantine(&path).map_err(failed)?;
            (AppFile::default(), None)
        }
        Err(e) => return Err(format!("The app's settings file {e}.")),
    };
    let out = change(&mut f)?;
    if before.is_none() || before != serde_json::to_value(&f).ok() {
        config::write_json(&path, &f).map_err(failed)?;
    }
    Ok(out)
}

impl Engine {
    pub fn new(paths: Paths) -> Arc<Engine> {
        Arc::new(Engine {
            circle_service: Default::default(),
            paths,
            st: Mutex::new(St::default()),
            settings_change: tokio::sync::Mutex::new(()),
            changed: Notify::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn app_file(&self) -> AppFile {
        config::read_json(&self.paths.home.join("app.json")).unwrap_or_default()
    }

    #[cfg(test)]
    fn save_app_file(&self, f: &AppFile) -> Result<(), String> {
        config::write_json(&self.paths.home.join("app.json"), f).map_err(|e| e.to_string())
    }

    /// See [`update_app_file`]. Never call it from inside `change`.
    fn update_app<T>(
        &self,
        change: impl FnOnce(&mut AppFile) -> Result<T, String>,
    ) -> Result<T, String> {
        update_app_file(&self.paths, change)
    }

    /// Stops the circle this process runs, then any circle another process runs, except
    /// `keep`. Err: one of them is still running, so nothing else may start.
    async fn stop_circles(&self, keep: Option<&str>) -> Result<(), String> {
        let prev = self.circle_service.lock().await.take();
        if let Some(prev) = prev {
            prev.stop().await;
        }
        crate::circle::stop_all_external(&self.paths, keep).await?;
        if self
            .external_circle_id()
            .is_some_and(|id| Some(id.as_str()) != keep)
        {
            self.set_external_circle(None);
        }
        Ok(())
    }

    pub fn log_path(&self) -> PathBuf {
        self.paths.logs().join("app.log")
    }

    fn active_gw_id(&self) -> String {
        config::active_gateway_id(&self.paths).unwrap_or_else(|| "default".into())
    }

    fn active_gw_paths(&self) -> Paths {
        config::active_gateway_paths(&self.paths)
    }

    fn joined(&self) -> Option<(Device, protocol::DeviceKey)> {
        config::load_active(&self.paths).ok()
    }

    /// The gateway this computer joined.
    pub fn gateway(&self) -> Option<String> {
        self.joined().map(|(d, _)| d.gateway)
    }

    /// Effective update server base URL, honoring `RELAY_UPDATE_URL` first, then `app.json`.
    pub fn update_target(&self) -> Option<String> {
        let env_override = std::env::var("RELAY_UPDATE_URL").ok();
        self.update_target_with_env(env_override.as_deref())
    }

    fn update_target_with_env(&self, env_override: Option<&str>) -> Option<String> {
        update_target_of(&self.app_file(), env_override, || self.gateway())
    }

    /// Saves the person's chosen update source (`official`, `gateway`, `custom`, `off`).
    pub fn set_update_source(&self, source: &str, url: Option<String>) -> Result<(), String> {
        let parsed = UpdateSource::parse(source)
            .ok_or("Choose official, gateway, custom, or off for updates.")?;
        self.update_app(|f| {
            if parsed == UpdateSource::Custom {
                let candidate = url.as_deref().unwrap_or(&f.update_url);
                f.update_url = clean_update_url(candidate)?;
            } else if let Some(u) = url {
                let trimmed = u.trim();
                if !trimmed.is_empty() {
                    f.update_url = clean_update_url(trimmed)?;
                }
            }
            f.update_source = parsed;
            Ok(())
        })?;
        self.changed.notify_one();
        Ok(())
    }

    /// The minimum version the gateway asked for, when it closed the link for being older.
    pub fn upgrade_required(&self) -> Option<String> {
        let st = self.lock();
        let link = st
            .session
            .as_ref()
            .map(|s| s.link.clone())
            .or(st.preview.clone());
        drop(st);
        match link.and_then(|l| l.fatal()) {
            Some(Fatal::Upgrade(min)) => Some(min),
            _ => None,
        }
    }

    pub fn needs_upgrade(&self) -> bool {
        self.upgrade_required().is_some()
    }

    pub(crate) fn set_circle_started(&self, on: bool) -> Result<(), String> {
        self.update_app(|f| {
            f.circle_started = on;
            Ok(())
        })
    }

    pub(crate) fn set_external_circle(&self, ext: Option<(u16, Value)>) {
        self.lock().external_circle = ext;
    }

    pub(crate) fn external_circle_id(&self) -> Option<String> {
        self.lock()
            .external_circle
            .as_ref()
            .and_then(|(_, v)| v["circle_id"].as_str().map(String::from))
    }

    pub(crate) fn clear_circle_boot_error(&self) {
        self.lock().circle_boot_error = None;
    }

    /// Stops only the gateway session/preview while keeping saved `device.json` / `owner.json`
    /// intact so the person can pause or switch back later without re-enrolling.
    async fn stop_gateway_only(&self) {
        let (session, preview) = {
            let mut st = self.lock();
            st.start_error = None;
            st.proxy_error = None;
            (st.session.take(), st.preview.take())
        };
        if let Some(p) = preview {
            p.shutdown();
        }
        if let Some(s) = session {
            s.stop().await;
        }
    }

    /// Transitions the home to activate `circle_id`: stops any running gateway session first
    /// (preserving saved gateway files) and records the active circle in `app.json`.
    pub(crate) async fn prepare_circle_active(&self, circle_id: &str) -> Result<(), String> {
        self.stop_gateway_only().await;
        self.stop_circles(Some(circle_id)).await?;
        self.update_app(|f| {
            f.active_connection = ActiveConnection::Circle;
            f.active_circle = circle_id.to_string();
            Ok(())
        })
    }

    /// Updates `app.json` cleanly after a circle profile is left or fails initial creation.
    pub(crate) fn after_circle_left(&self, circle_id: &str) -> Result<(), String> {
        self.clear_circle_boot_error();
        if self.external_circle_id().as_deref() == Some(circle_id) {
            self.set_external_circle(None);
        }
        let next_circle = crate::circle::list_circles(&self.paths)
            .into_iter()
            .find_map(|c| c["id"].as_str().map(String::from))
            .filter(|id| id != circle_id);
        let joined = self.joined().is_some();
        self.update_app(|f| {
            f.circle_started = false;
            if f.active_circle == circle_id {
                f.active_circle = next_circle.unwrap_or_default();
            }
            if f.active_connection == ActiveConnection::Circle && f.active_circle.is_empty() {
                f.active_connection = if joined {
                    ActiveConnection::Paused
                } else {
                    ActiveConnection::Auto
                };
            }
            Ok(())
        })
    }

    /// Switches which saved connection profile is active (strictly one at a time, or paused),
    /// without deleting any saved gateway membership or circle peers.
    pub async fn switch_connection(
        self: &Arc<Self>,
        target: &str,
        circle_id: Option<String>,
    ) -> Result<(), String> {
        let parsed = ActiveConnection::parse(target).ok_or("Choose gateway, circle, or pause.")?;
        match parsed {
            ActiveConnection::Paused => {
                self.stop_gateway_only().await;
                // Paused is saved even when a circle elsewhere will not stop: nothing of this
                // app's may start again, and the person hears what still runs.
                let stopped = self.stop_circles(None).await;
                self.clear_circle_boot_error();
                self.update_app(|f| {
                    f.circle_started = false;
                    f.active_connection = ActiveConnection::Paused;
                    Ok(())
                })?;
                self.changed.notify_one();
                stopped?;
                crate::say("■ connection paused");
                self.changed.notify_one();
                Ok(())
            }
            ActiveConnection::Gateway => {
                let gid = circle_id
                    .filter(|s| !s.is_empty())
                    .or_else(|| config::active_gateway_id(&self.paths))
                    .ok_or("Join a Team Gateway first.")?;
                let gp = config::gateway_paths(&self.paths, &gid)?;
                if config::load(&gp).is_err() {
                    return Err("That Team Gateway profile is missing or incomplete.".into());
                }
                self.stop_gateway_only().await;
                self.stop_circles(None).await?;
                self.clear_circle_boot_error();
                let started = self.update_app(|f| {
                    f.circle_started = false;
                    f.active_gateway = gid.clone();
                    f.active_connection = ActiveConnection::Gateway;
                    Ok(f.gw_started(&gid))
                })?;
                if started {
                    self.start_session().await?;
                } else {
                    self.start_preview();
                }
                crate::say(&format!("● switched to Team Gateway ({gid})"));
                self.changed.notify_one();
                Ok(())
            }
            ActiveConnection::Circle => {
                let cid = circle_id
                    .filter(|s| !s.is_empty())
                    .or_else(|| crate::circle::active_circle_id(&self.paths))
                    .ok_or("Create or join a Private Circle first.")?;
                let cp = crate::circle::circle_paths(&self.paths, &cid)?;
                if !cp.home.join("circle.json").exists() {
                    return Err("That Private Circle was not found.".into());
                }
                self.circle(json!({"op": "start", "circle_id": cid}))
                    .await?;
                crate::say(&format!("● switched to Private Circle ({cid})"));
                self.changed.notify_one();
                Ok(())
            }
            ActiveConnection::Auto => Err("Choose gateway, circle, or pause.".into()),
        }
    }

    pub(crate) fn is_joining(&self) -> bool {
        self.lock().joining
    }

    pub fn clear_notice(&self) {
        self.lock().notice = None;
        self.changed.notify_one();
    }

    /// Cancels an in-flight gateway join so the user can edit the invite link or switch modes.
    pub fn cancel_join(&self) {
        let mut st = self.lock();
        st.join_gen = st.join_gen.saturating_add(1);
        if let Some(abort) = st.join_abort.take() {
            abort.abort();
        }
        st.joining = false;
        st.hint = None;
        drop(st);
        self.changed.notify_one();
    }

    /// Returns the saved remote owner wipe link for an unresolved Gateway-direct revocation.
    pub fn pending_revocation_link(&self, id: &str) -> Result<String, String> {
        self.app_file()
            .pending_revocations
            .into_iter()
            .find(|r| r.id == id)
            .map(|r| r.owner_link)
            .ok_or_else(|| "That pending revocation record was not found.".into())
    }

    /// Removes a saved pending revocation record once the owner has confirmed remote wipe or expiry.
    pub fn dismiss_revocation(&self, id: &str) -> Result<(), String> {
        self.update_app(|f| {
            let before = f.pending_revocations.len();
            f.pending_revocations.retain(|r| r.id != id);
            if f.pending_revocations.len() == before {
                return Err("That pending revocation record was not found.".into());
            }
            Ok(())
        })?;
        self.changed.notify_one();
        Ok(())
    }

    /// Resolves an ambiguous home containing both `device.json` and `circle.json` by activating
    /// the chosen connection while keeping the other saved and paused (never deleting either).
    pub async fn resolve_conflict(self: &Arc<Self>, keep: &str) -> Result<(), String> {
        match keep {
            "gateway" | "circle" => self.switch_connection(keep, None).await,
            _ => Err("Choose either gateway or circle.".into()),
        }
    }

    /// At launch: carry on where the person left off.
    pub async fn boot(self: &Arc<Self>) {
        // The skill in the app's home matches this version (Other apps names its path).
        let _ = crate::skill::ensure(&self.paths);
        #[cfg(windows)]
        if self.app_file().relay_command {
            restore_windows_cli();
        }
        match crate::circle::detect_mode(&self.paths) {
            crate::circle::Mode::Conflict
            | crate::circle::Mode::CorruptCircle
            | crate::circle::Mode::CorruptGateway
            | crate::circle::Mode::Paused
            | crate::circle::Mode::None => return,
            crate::circle::Mode::Circle => {
                let Some(cid) = crate::circle::active_circle_id(&self.paths) else {
                    return;
                };
                if let Some(ext) = crate::circle::probe_external_in(&self.paths, &cid).await {
                    self.set_external_circle(Some(ext));
                    self.changed.notify_one();
                    return;
                }
                if self.app_file().circle_started {
                    match self.circle(json!({"op": "start", "circle_id": cid})).await {
                        Ok(_) => self.lock().circle_boot_error = None,
                        Err(e) => self.lock().circle_boot_error = Some(e),
                    }
                    self.changed.notify_one();
                }
                return;
            }
            crate::circle::Mode::Gateway => {}
        }
        if self.joined().is_none() {
            return;
        }
        let gid = self.active_gw_id();
        if self.app_file().gw_started(&gid) {
            if let Err(e) = self.start_session().await {
                self.lock().start_error = Some(e);
            }
        } else {
            self.start_preview();
        }
    }

    /// A `relay://join/...` link from the browser, or a second launch. Joins at once when
    /// this computer has not joined yet: opening the link was the person's choice, and
    /// nothing is shared before they press Start.
    pub async fn offer_link(self: &Arc<Self>, link: String) {
        {
            // The same link can arrive twice at start-up (argv and the deep-link event).
            let mut st = self.lock();
            if st.seen.contains(&link) {
                return;
            }
            st.seen.push(link.clone());
        }
        if self.joined().is_some() {
            self.lock().notice = Some(
                "This computer already joined a Team Gateway, so the new invite was not used. Leave it in Team Gateway Settings to join a different one."
                    .into(),
            );
            self.changed.notify_one();
            return;
        }
        if self.circle_live_snapshot().is_some() {
            self.lock().notice = Some(
                "A Private Circle is running, so the gateway invite was not used automatically. Open Team Gateway in the sidebar to pause and join."
                    .into(),
            );
            self.changed.notify_one();
            return;
        }
        if join::parse_link(&link).is_err() {
            self.lock().join_error = Some("That link is not an Agent Relay invite.".into());
            self.changed.notify_one();
            return;
        }
        self.lock().hint = Some(link.clone());
        self.changed.notify_one();
        let _ = self.join(link, config::host_name()).await;
    }

    pub async fn join(self: &Arc<Self>, link: String, name: String) -> Result<(), String> {
        let name: String = name.trim().chars().filter(|c| !c.is_control()).collect();
        let name = if name.is_empty() {
            config::host_name()
        } else {
            name.chars().take(40).collect()
        };
        let my_gen = {
            let mut st = self.lock();
            if st.joining {
                return Err("Already joining.".into());
            }
            st.joining = true;
            st.join_gen = st.join_gen.saturating_add(1);
            st.join_error = None;
            st.join_gen
        };
        let gid = config::new_gateway_id(&self.paths);
        let gp = match config::gateway_paths(&self.paths, &gid) {
            Ok(p) => p,
            Err(e) => {
                let mut st = self.lock();
                if st.join_gen == my_gen {
                    st.joining = false;
                    st.join_error = Some(e.clone());
                }
                return Err(e);
            }
        };
        let link_for_task = link.clone();
        let name_for_task = name.clone();
        let gp_for_task = gp.clone();
        let handle =
            tokio::spawn(
                async move { join::join(&gp_for_task, &link_for_task, &name_for_task).await },
            );
        self.lock().join_abort = Some(handle.abort_handle());
        self.changed.notify_one();
        let joined = match handle.await {
            Ok(res) => res,
            Err(_) => {
                // Aborted via cancel_join().
                return Err("Join cancelled.".into());
            }
        };
        // If cancel_join() superseded this attempt right before completion, discard cleanly.
        if self.lock().join_gen != my_gen {
            return Err("Join cancelled.".into());
        }
        let out = match joined {
            Ok(device) => {
                // Stop any previously active gateway or circle (keeping saved profiles intact).
                // A circle elsewhere that will not stop keeps `active.lock`, so this gateway
                // cannot start sharing beside it; the membership itself is safe to keep.
                self.stop_gateway_only().await;
                if let Err(e) = self.stop_circles(None).await {
                    self.lock().notice = Some(e);
                }
                if device.uses() {
                    let _ = launch::ensure_profiles(&self.paths, config::DEFAULT_MODEL);
                }
                let saved = self.update_app(|f| {
                    f.active_gateway = gid.clone();
                    f.set_gw_name(&gid, name.clone());
                    f.set_gw_started(&gid, false);
                    f.circle_started = false;
                    f.active_connection = ActiveConnection::Gateway;
                    Ok(())
                });
                if let Err(e) = saved {
                    self.lock().notice = Some(e);
                }
                crate::say(&format!(
                    "joined {} as {} (device {}, profile {})",
                    device.gateway, name, device.device_id, gid
                ));
                self.start_preview();
                Ok(())
            }
            Err(e) => Err(e),
        };
        let mut st = self.lock();
        if st.join_gen == my_gen {
            st.joining = false;
            st.join_abort = None;
            st.hint = None;
            if let Err(e) = &out {
                st.join_error = Some(e.clone());
            }
        }
        drop(st);
        self.changed.notify_one();
        out
    }

    /// First run's link: no sharing, only the welcome with the admin's shares.
    fn start_preview(self: &Arc<Self>) {
        let Some((device, key)) = self.joined() else {
            return;
        };
        let Ok(link) = Link::new(device, key, None) else {
            return;
        };
        let link = Arc::new(link);
        self.lock().preview = Some(link.clone());
        tokio::spawn(link.run());
    }

    /// The admin's shares, from whichever link has welcomed, or the last ones seen while
    /// the gateway is away.
    pub fn admin(&self) -> Shares {
        let st = self.lock();
        let link = st
            .session
            .as_ref()
            .map(|s| s.link.clone())
            .or(st.preview.clone());
        drop(st);
        match link.and_then(|l| l.welcome()) {
            Some(w) => {
                let admin = logic::admin_shares(&w.shares);
                self.lock().admin_seen = admin.clone();
                admin
            }
            None => self.lock().admin_seen.clone(),
        }
    }

    fn owner(&self) -> Owner {
        if let Some(d) = self.lock().session.as_ref().and_then(|s| s.donor.clone()) {
            return d.owner();
        }
        crate::donor::read_owner(&self.active_gw_paths().owner()).0
    }

    /// What the admin allows and what the person here chose, to show it.
    fn shares_of(&self, home: &Home) -> (Shares, Owner) {
        static OWNERS: Cache<Owner> = Cache::new();
        let donor = self.lock().session.as_ref().and_then(|s| s.donor.clone());
        let owner = match donor {
            Some(d) => d.owner(),
            None => {
                let path = home.gateway.owner();
                // A file that is missing or damaged is `read_owner`'s to deal with.
                let saved = OWNERS.get(&path, |raw| {
                    let data: Value = serde_json::from_slice(raw).ok()?;
                    data.is_object().then(|| policy::clean_owner(&data))
                });
                saved.map_or_else(|| crate::donor::read_owner(&path).0, |o| (*o).clone())
            }
        };
        (self.admin(), owner)
    }

    /// Saves the owner's settings: through the donor when sharing (the gateway hears at once),
    /// else into `owner.json` for the session to read when it starts.
    fn save_owner(&self, owner: &Owner) -> Result<(), String> {
        if let Some(d) = self.lock().session.as_ref().and_then(|s| s.donor.clone()) {
            return d.set_owner(&owner.to_json()).map(|_| ());
        }
        let path = self.active_gw_paths().owner();
        let (_, key, _) = crate::donor::read_owner(&path);
        let mut saved = owner.to_json();
        if let Some(k) = key {
            saved["key"] = json!(k);
        }
        config::write_json(&path, &saved).map_err(|e| e.to_string())
    }

    /// Start on first run: save the person's chosen shares, then start sharing
    /// and the relay account.
    pub async fn start(
        self: &Arc<Self>,
        shares: Option<Value>,
        keep_fresh: bool,
    ) -> Result<(), String> {
        let _change = self.settings_change.lock().await;
        if let Some(shares) = shares {
            let admin = self.admin();
            let wanted = policy::clean_owner(&json!({"shares": shares}));
            let mut owner = self.owner();
            owner.shares = wanted.shares;
            self.save_owner(&logic::clamp_owner(&owner, &admin))?;
        }
        let gid = self.active_gw_id();
        self.update_app(|f| {
            f.set_gw_started(&gid, true);
            f.keep_fresh = keep_fresh;
            Ok(())
        })?;
        let preview = self.lock().preview.take();
        if let Some(p) = preview {
            p.shutdown();
        }
        let out = self.start_session().await;
        self.changed.notify_one();
        out
    }

    async fn start_session(self: &Arc<Self>) -> Result<(), String> {
        let (device, key) = self
            .joined()
            .ok_or("This computer has not joined a relay yet.")?;
        {
            let mut st = self.lock();
            if st.starting || st.session.is_some() {
                return Ok(());
            }
            st.starting = true;
        }
        let f = self.app_file();
        let candidates = self.fresh_candidates(&f);
        let folders: Vec<Folder> = f
            .shared_folders
            .iter()
            .filter(|folder| {
                candidates
                    .iter()
                    .any(|c| !c.primary && c.folder == **folder)
            })
            .cloned()
            .collect();
        let mut opts = Options {
            share: device.shares(),
            serve: device.uses(),
            refresh: f.keep_fresh,
            require_login: false,
            disabled_defaults: f.disabled_defaults,
            folders,
            ..Options::default()
        };
        let mut proxy_error = None;
        let mut result = Session::start(&self.paths, device, key, &opts).await;
        if let (Err(StartError::Port(port, _)), Some((device, key))) = (&result, self.joined()) {
            // Another `relay serve` holds the port: share anyway, and say so.
            proxy_error = Some(format!(
                "Port {port} is in use by another program, so the local address is off. Stop `relay serve` and restart the app."
            ));
            opts.serve = false;
            result = Session::start(&self.paths, device, key, &opts).await;
        }
        let mut st = self.lock();
        st.starting = false;
        st.proxy_error = proxy_error;
        let out = match result {
            Ok(s) => {
                st.session = Some(s);
                st.start_error = None;
                Ok(())
            }
            Err(e) => {
                st.start_error = Some(e.to_string());
                Err(e.to_string())
            }
        };
        drop(st);
        crate::say(if out.is_ok() {
            "● app session started"
        } else {
            "! app session did not start"
        });
        self.changed.notify_one();
        out
    }

    /// Ends the session (and a first-run preview or in-process circle). Used on quit and to
    /// apply a setting or restart into an update; preserves `circle_started` so relaunch resumes.
    pub async fn stop(&self) {
        let (session, preview) = {
            let mut st = self.lock();
            (st.session.take(), st.preview.take())
        };
        if let Some(p) = preview {
            p.shutdown();
        }
        if let Some(s) = session {
            s.stop().await;
        }
        let prev = self.circle_service.lock().await.take();
        if let Some(prev) = prev {
            prev.stop().await;
        }
    }

    /// Leaves a specific saved gateway profile (or the active one when `gateway_id` is `None`).
    /// Attempts to revoke any active Gateway-direct grants while connected, saves a remote
    /// owner-control recovery record for any grant not confirmed wiped, stops the session if this
    /// gateway was running, and deletes only that gateway profile's credentials. Local provider
    /// logins, other saved gateways, and Private Circles are never touched.
    pub async fn leave_gateway(&self, gateway_id: Option<&str>) -> Result<(), String> {
        let _change = self.settings_change.lock().await;
        let active_id = self.active_gw_id();
        let gid = gateway_id
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| active_id.clone());
        let is_active_gw = gid == active_id;
        let gp = config::gateway_paths(&self.paths, &gid)?;
        let joined = config::load(&gp).ok();
        let hosted_map = self.app_file().gw_hosted(&gid).clone();
        let mut unresolved = Vec::new();
        let mut confirmed_revoked = std::collections::BTreeSet::new();
        let mut remote_until: std::collections::BTreeMap<String, u64> = Default::default();
        if !hosted_map.is_empty() {
            if is_active_gw {
                let link = self.lock().session.as_ref().map(|s| s.link.clone());
                if let Some(link) = link {
                    let ids: Vec<String> = hosted_map.keys().cloned().collect();
                    for id in &ids {
                        if let Some(st) = link.hosted.state(id) {
                            if let Some(u) = st.until {
                                remote_until.insert(id.clone(), u as u64);
                            }
                        }
                        link.hosted.stop(id);
                    }
                    link.changed.notify_one();
                    for _ in 0..20 {
                        if !link.connected()
                            || ids.iter().all(|id| {
                                link.hosted.state(id).is_some_and(|s| s.state == "revoked")
                            })
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    for id in &ids {
                        if link.hosted.state(id).is_some_and(|s| s.state == "revoked") {
                            confirmed_revoked.insert(id.clone());
                        }
                    }
                }
            }
            if let Some((device, key)) = &joined {
                for (id, consent) in &hosted_map {
                    if confirmed_revoked.contains(id) {
                        continue;
                    }
                    if let Some(rec) =
                        consent.pending_revocation(id, device, key, remote_until.get(id).copied())
                    {
                        unresolved.push(rec);
                    }
                }
            }
        }
        if is_active_gw {
            let (session, preview) = {
                let mut st = self.lock();
                (st.session.take(), st.preview.take())
            };
            if let Some(p) = preview {
                p.shutdown();
            }
            if let Some(s) = session {
                s.stop().await;
            }
        }
        // The recovery records first: once the key is gone they cannot be made again.
        self.update_app(|f| {
            for rec in unresolved {
                f.pending_revocations.retain(|r| r.id != rec.id);
                f.pending_revocations.push(rec);
            }
            Ok(())
        })?;
        config::delete_gateway_profile(&self.paths, &gid)?;
        let remaining_gws = config::list_gateway_ids(&self.paths);
        let has_circle = crate::circle::configured(&self.paths);
        self.update_app(|f| {
            f.clear_gw_meta(&gid);
            if remaining_gws.is_empty() {
                f.disabled_defaults.clear();
                f.shared_folders.clear();
            }
            if is_active_gw {
                f.active_gateway = remaining_gws.first().cloned().unwrap_or_default();
                if !remaining_gws.is_empty() || has_circle {
                    if f.active_connection != ActiveConnection::Circle {
                        f.active_connection = ActiveConnection::Paused;
                    }
                } else {
                    f.active_connection = ActiveConnection::Auto;
                }
            }
            Ok(())
        })?;
        if is_active_gw {
            let ext = self.lock().external_circle.clone();
            let mut st = self.lock();
            *st = St::default();
            st.external_circle = ext;
        }
        crate::say(&format!("■ left relay ({gid})"));
        self.changed.notify_one();
        Ok(())
    }

    pub async fn leave_relay(&self) -> Result<(), String> {
        self.leave_gateway(None).await
    }

    /// The agents this device shares (from the invite).
    fn shared_agents(&self) -> Vec<Provider> {
        agents_of(&self.admin())
    }

    pub fn set_paused(&self, paused: bool) -> Result<(), String> {
        if crate::circle::detect_mode(&self.paths) == crate::circle::Mode::Circle {
            if let Ok(guard) = self.circle_service.try_lock() {
                if let Some(svc) = guard.as_ref() {
                    svc.set_paused_sync(paused)?;
                    self.changed.notify_one();
                    return Ok(());
                }
            }
            return Err("Open the Circle screen to pause or resume sharing.".into());
        }
        if let Some(link) = self.lock().session.as_ref().map(|s| s.link.clone()) {
            link.hosted_owner(None, |o| o.paused = paused)?;
        }
        let owner = logic::set_paused(&self.owner(), &self.shared_agents(), paused);
        crate::say(if paused {
            "■ sharing paused by the owner"
        } else {
            "● sharing resumed by the owner"
        });
        self.save_owner(&owner)?;
        self.changed.notify_one();
        Ok(())
    }

    pub fn paused(&self) -> bool {
        let home = Home::read(&self.paths);
        if home.mode == Mode::Circle {
            return match self.circle_glance() {
                Some(live) => live.paused,
                None => home.circle.is_some_and(|c| c.paused()),
            };
        }
        all_paused(&self.shares_of(&home))
    }

    /// Sets a share within the admin's cap.
    pub fn set_share(&self, provider: &str, window: &str, value: f64) -> Result<(), String> {
        let (Some(p), Some(w)) = (Provider::parse(provider), Window::parse(window)) else {
            return Err("Unknown agent or window.".into());
        };
        let next = logic::set_share(&self.owner(), &self.admin(), p, w, value)
            .ok_or("Choose a share within the admin's limit for that agent and window.")?;
        self.hosted_share(p.as_str(), w, value)?;
        self.save_owner(&next)
    }

    fn hosted_share(&self, id: &str, w: Window, value: f64) -> Result<(), String> {
        if let Some(link) = self.lock().session.as_ref().map(|s| s.link.clone()) {
            link.hosted_owner(Some(id), |o| match w {
                Window::FiveHour => o.five_hour = value,
                Window::Week => o.week = value,
            })?;
        }
        Ok(())
    }

    /// The logins on this computer, looked for at most every 15 s (display paths).
    fn candidates(&self, f: &AppFile) -> Arc<[Candidate]> {
        login_finder::recent(&self.paths, &f.folders())
    }

    /// Fresh login discovery for operational setup and settings mutations.
    fn fresh_candidates(&self, f: &AppFile) -> Arc<[Candidate]> {
        login_finder::fresh(&self.paths, &f.folders())
    }

    pub async fn add_login(&self, provider: &str, path: &str) -> Result<String, String> {
        let _change = self.settings_change.lock().await;
        let provider = Provider::parse(provider).ok_or("Unknown agent.")?;
        let folder = Folder::manual(provider, path).ok_or("Enter an absolute folder path.")?;
        if !Logins::for_folder(&folder, cfg!(target_os = "macos")).has_marker(provider) {
            return Err("No login marker was found in that folder.".into());
        }
        let f = self.app_file();
        if f.added_folders.contains(&folder) {
            return Ok("This folder is already listed.".into());
        }
        let mut all = f.folders();
        all.push(folder.clone());
        let found = login_finder::discover(&all);
        if !found.iter().any(|c| c.folder == folder && !c.primary) {
            return Ok("This account is already listed.".into());
        }
        self.update_app(|f| {
            if !f.added_folders.contains(&folder) {
                f.added_folders.push(folder);
            }
            Ok(())
        })?;
        login_finder::remember(&self.paths, &all, found);
        Ok("Folder added.".into())
    }

    pub fn owner_link(&self, id: &str) -> Result<String, String> {
        let (device, key) = self.joined().ok_or("No joined device.")?;
        let gid = self.active_gw_id();
        self.app_file()
            .gw_hosted(&gid)
            .get(id)
            .and_then(|c| c.owner_link(&device, &key))
            .ok_or("No hosted login.".into())
    }

    pub async fn set_hosted(self: &Arc<Self>, id: &str, enabled: bool) -> Result<(), String> {
        let _change = self.settings_change.lock().await;
        let gid = self.active_gw_id();
        let f = self.app_file();
        let link = self
            .lock()
            .session
            .as_ref()
            .map(|s| s.link.clone())
            .ok_or("Start sharing first.")?;
        if enabled {
            if f.gw_hosted(&gid).contains_key(id) {
                return Err("Stop the previous grant first.".into());
            }
            let candidate = self
                .fresh_candidates(&f)
                .iter()
                .find(|c| c.id() == id)
                .cloned()
                .ok_or("Unknown login.")?;
            let p = candidate.folder.provider;
            let account = (!candidate.primary).then(|| candidate.folder.key());
            let donor = account
                .as_ref()
                .map_or(link.donor.as_ref(), |k| link.accounts.get(k))
                .filter(|d| d.providers.contains(&p))
                .ok_or("Enable sharing for this login first.")?;
            let mut welcome = link.welcome();
            if welcome.is_none() {
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    welcome = link.welcome();
                    if welcome.is_some() {
                        break;
                    }
                }
            }
            let welcome = welcome.ok_or("Reconnecting to the gateway. Try again in a moment.")?;
            let access = welcome
                .shares
                .get(p.as_str())
                .and(welcome.hosted_access)
                .ok_or("Hosting unavailable.")?;
            let consent = crate::hosted::Consent::new(&link.device, donor, p, account, &access)?;
            self.update_app(|f| {
                f.gw_hosted_mut(&gid).insert(id.into(), consent);
                Ok(())
            })?;
        } else {
            let found = self.update_app(|f| {
                let found = f.gw_hosted_mut(&gid).get_mut(id);
                Ok(found.map(|c| c.pending = true).is_some())
            })?;
            if !found {
                return Ok(());
            }
            link.hosted.stop(id);
            link.changed.notify_one();
            for _ in 0..50 {
                if !link.connected() || link.hosted.state(id).is_some_and(|s| s.state == "revoked")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if !link.hosted.state(id).is_some_and(|s| s.state == "revoked") {
                return Err("Removal pending. The gateway has not confirmed the wipe. Use remote controls or revoke access with the provider.".into());
            }
            self.update_app(|f| {
                if let Some(c) = f.gw_hosted_mut(&gid).remove(id) {
                    if c.account.is_none() {
                        f.disabled_defaults.push(c.provider);
                    } else {
                        f.shared_folders.retain(|folder| folder.key() != id);
                    }
                }
                Ok(())
            })?;
        }
        self.restart_if_started(f.gw_started(&gid)).await
    }

    pub async fn set_login(self: &Arc<Self>, id: &str, enabled: bool) -> Result<(), String> {
        let gid = self.active_gw_id();
        if self.app_file().gw_hosted(&gid).contains_key(id) {
            if enabled {
                return Err("Stop the hosted grant before switching modes.".into());
            }
            return self.set_hosted(id, false).await;
        }
        let _change = self.settings_change.lock().await;
        let f = self.app_file();
        let candidate = self
            .fresh_candidates(&f)
            .iter()
            .find(|c| c.id() == id)
            .cloned()
            .ok_or("That login folder is no longer listed.")?;
        let p = candidate.folder.provider;
        if enabled && !self.admin().contains_key(&p) {
            return Err("The admin has not enabled sharing for this agent.".into());
        }
        self.update_app(|f| {
            if candidate.primary {
                f.disabled_defaults.retain(|x| *x != p);
                if !enabled {
                    f.disabled_defaults.push(p);
                }
            } else {
                f.shared_folders.retain(|x| x != &candidate.folder);
                if enabled {
                    if f.shared_folders.len() >= protocol::messages::MAX_ACCOUNTS {
                        return Err("Too many extra logins for this device.".into());
                    }
                    f.shared_folders.push(candidate.folder);
                }
            }
            Ok(())
        })?;
        self.restart_if_started(f.gw_started(&gid)).await
    }

    pub async fn set_login_share(&self, id: &str, window: &str, value: f64) -> Result<(), String> {
        let _change = self.settings_change.lock().await;
        let candidate = self
            .fresh_candidates(&self.app_file())
            .iter()
            .find(|c| c.id() == id)
            .cloned()
            .ok_or("That login folder is no longer listed.")?;
        let p = candidate.folder.provider;
        if candidate.primary {
            return self.set_share(p.as_str(), window, value);
        }
        let w = Window::parse(window).ok_or("Unknown window.")?;
        let path = Donor::account_owner_path(&self.paths, &candidate.folder);
        let donor = self
            .lock()
            .session
            .as_ref()
            .and_then(|s| s.link.accounts.get(id))
            .cloned();
        let owner = donor
            .as_ref()
            .map_or_else(|| crate::donor::read_owner(&path).0, |d| d.owner());
        let owner = logic::set_share(&owner, &self.admin(), p, w, value)
            .ok_or("Choose a share within the admin's limit for that agent and window.")?;
        self.hosted_share(id, w, value)?;
        if let Some(donor) = donor {
            donor.set_owner(&owner.to_json()).map(|_| ())
        } else {
            config::write_json(&path, &owner.to_json()).map_err(|e| e.to_string())
        }
    }

    async fn restart_if_started(self: &Arc<Self>, started: bool) -> Result<(), String> {
        if started {
            let session = self.lock().session.take();
            if let Some(s) = session {
                s.stop().await;
            }
            self.start_session().await?;
        }
        Ok(())
    }

    pub async fn set_keep_fresh(self: &Arc<Self>, on: bool) -> Result<(), String> {
        let _change = self.settings_change.lock().await;
        let f = self.app_file();
        if f.keep_fresh == on {
            return Ok(());
        }
        self.update_app(|f| {
            f.keep_fresh = on;
            Ok(())
        })?;
        match crate::circle::detect_mode(&self.paths) {
            crate::circle::Mode::Circle => {
                let prev = self.circle_service.lock().await.take();
                if let Some(prev) = prev {
                    let cid = prev.circle_id.clone();
                    prev.stop().await;
                    let _ = self
                        .circle(json!({"op": "start", "circle_id": cid}))
                        .await?;
                }
                Ok(())
            }
            crate::circle::Mode::Gateway => {
                let gid = self.active_gw_id();
                self.restart_if_started(f.gw_started(&gid)).await
            }
            _ => Ok(()),
        }
    }

    /// The page of the running circle, from this process or as another one last answered.
    fn circle_live_snapshot(&self) -> Option<Value> {
        if let Ok(guard) = self.circle_service.try_lock() {
            if let Some(svc) = guard.as_ref() {
                return Some(svc.snapshot());
            }
        }
        self.lock().external_circle.as_ref().map(|(_, v)| v.clone())
    }

    /// The little the tray needs of [`Engine::circle_live_snapshot`].
    fn circle_glance(&self) -> Option<Glance> {
        if let Ok(guard) = self.circle_service.try_lock() {
            if let Some(svc) = guard.as_ref() {
                return Some(svc.glance());
            }
        }
        let st = self.lock();
        st.external_circle.as_ref().map(|(_, v)| Glance::of(v))
    }

    /// The inputs of the tray state.
    pub fn status(&self) -> logic::Status {
        let home = Home::read(&self.paths);
        match home.mode {
            Mode::Gateway => self.gateway_status(&home, &self.shares_of(&home)),
            Mode::Circle => local_status(Mode::Circle, self.circle_glance().as_ref()),
            mode => local_status(mode, None),
        }
    }

    /// [`Engine::status`] with a gateway.
    fn gateway_status(&self, home: &Home, shares: &(Shares, Owner)) -> logic::Status {
        let st = self.lock();
        let link = st.session.as_ref().map(|s| s.link.clone());
        let donor = st.session.as_ref().and_then(|s| s.donor.clone());
        let start_error = st.start_error.is_some();
        drop(st);
        let link = link.as_ref();
        let (renew_failed, paused_by_admin) = donor.map_or((false, false), |d| d.alarms());
        let mut accounts = link.into_iter().flat_map(|l| l.accounts.values());
        logic::Status {
            running: home.device.is_some()
                && home.app.gw_started(home.gateway_id())
                && link.is_some()
                && !start_error,
            fatal: link.is_some_and(|l| l.fatal().is_some()),
            offline_for: link.map_or(Duration::ZERO, |l| l.offline_for()),
            renew_failed: renew_failed || accounts.clone().any(|d| d.alarms().0),
            shares: home.device.as_ref().is_some_and(|d| d.shares()),
            paused_by_owner: all_paused(shares),
            paused_by_admin: paused_by_admin && accounts.all(|d| d.alarms().1),
        }
    }

    /// The tray's first menu line.
    pub fn headline(&self) -> String {
        let home = Home::read(&self.paths);
        match home.mode {
            Mode::Gateway => {
                self.gateway_headline(&home, &self.gateway_status(&home, &self.shares_of(&home)))
            }
            Mode::Circle => local_headline(&home, self.circle_glance().as_ref()),
            _ => local_headline(&home, None),
        }
    }

    /// [`Engine::headline`] with a gateway.
    fn gateway_headline(&self, home: &Home, status: &logic::Status) -> String {
        let connected = self
            .lock()
            .session
            .as_ref()
            .is_some_and(|s| s.link.connected());
        let device = home.device.as_deref();
        let gateway = device.map(|d| host_of(&d.gateway)).unwrap_or_default();
        let name = match home.app.gw_name(home.gateway_id()) {
            "" => device.map(|d| d.person.as_str()).unwrap_or_default(),
            saved => saved,
        };
        let suffix = if name.is_empty() {
            String::new()
        } else {
            format!(" · {name}")
        };
        match logic::tray_state(status) {
            logic::Tray::Offline => format!("Can't reach {gateway} · retrying"),
            logic::Tray::Paused if status.paused_by_admin => "Paused by the admin".into(),
            logic::Tray::Paused => "Paused by you".into(),
            logic::Tray::Attention if !status.running => {
                if device.is_none() {
                    "Choose a Gateway or Private Circle to get started".into()
                } else {
                    "Press Start to finish setting up".into()
                }
            }
            logic::Tray::Attention if status.fatal => self.fatal_message(),
            logic::Tray::Attention => "A login could not be renewed · sign in again".into(),
            logic::Tray::Sharing if !connected => format!("Connecting to {gateway}…"),
            logic::Tray::Sharing if status.shares => {
                let f = &home.app;
                let any_ready = self.candidates(f).iter().any(|c| {
                    c.found
                        && if c.primary {
                            !f.disabled_defaults.contains(&c.folder.provider)
                        } else {
                            f.shared_folders.contains(&c.folder)
                        }
                });
                if any_ready {
                    format!("Sharing{suffix}")
                } else {
                    format!("Connected · No logins ready{suffix}")
                }
            }
            logic::Tray::Sharing => format!("Connected{suffix}"),
        }
    }

    fn fatal_message(&self) -> String {
        let link = self.lock().session.as_ref().map(|s| s.link.clone());
        match link.and_then(|l| l.fatal()) {
            Some(Fatal::Upgrade(_)) => "Update Agent Relay to keep using the relay".into(),
            Some(Fatal::Revoked) => "Removed from the relay · ask for a new invite".into(),
            Some(f) => f.message(),
            None => String::new(),
        }
    }

    /// Everything the window shows. `midnight` is the person's local midnight (Unix
    /// seconds), so "today" is their day.
    pub fn view(&self, midnight: f64) -> Value {
        // Every part of the page is made from this one look at the app home, and none of it
        // under the engine's lock: only what is in memory is taken there.
        let home = Home::read(&self.paths);
        let mode = home.mode;
        let f = &*home.app;
        let active_gw = home.gateway_id();
        let joined = home.device.as_deref();
        let host_name = config::host_name();
        let named = |gid: &str| match f.gw_name(gid) {
            "" => host_name.clone(),
            saved => saved.to_string(),
        };
        let circle_live = self.circle_live_snapshot();
        let glance = circle_live.as_ref().map(Glance::of);
        let gateway_shares = (mode == Mode::Gateway).then(|| self.shares_of(&home));
        let status = match &gateway_shares {
            Some(shares) => self.gateway_status(&home, shares),
            None => local_status(mode, glance.as_ref()),
        };
        let headline = match mode {
            Mode::Gateway => self.gateway_headline(&home, &status),
            _ => local_headline(&home, glance.as_ref()),
        };
        let tray = logic::tray_state(&status);
        let candidates = self.candidates(f);

        let mut circles = circle::list_saved(&self.paths, &home.circles);
        for c in &mut circles {
            let live = circle_live.as_ref();
            let live = live.filter(|l| l["circle_id"].is_string() && l["circle_id"] == c["id"]);
            c["running"] = json!(live.is_some());
            c["external"] = json!(live.is_some_and(|l| l["external"] == true));
            if let Some(live) = live {
                if live["port"].is_u64() {
                    c["port"] = live["port"].clone();
                }
                if live["paused"].is_boolean() {
                    c["paused"] = live["paused"].clone();
                }
                if let Some(peers) = live["peers"].as_array() {
                    c["peers"] = json!(peers.len());
                }
            }
        }
        let circle_ui = circle_ui_status(circle_live.as_ref(), glance.as_ref());
        let circle_port = circle_live
            .as_ref()
            .and_then(|s| s["port"].as_u64())
            .map(|p| p as u16);
        let circle_summary = circle_live.or_else(|| {
            let (id, saved) = (home.active_circle.as_deref()?, home.circle.as_deref()?);
            Some(circle::summary_of(id, saved, &candidates))
        });

        let st = self.lock();
        let link = st
            .session
            .as_ref()
            .map(|s| s.link.clone())
            .or(st.preview.clone());
        let donor = st.session.as_ref().and_then(|s| s.donor.clone());
        let served = st.session.as_ref().and_then(|s| s.served.clone());
        let session_active = st.session.is_some();
        let hint = st.hint.clone();
        let mut v = json!({
            "circle_boot_error": st.circle_boot_error,
            "joining": st.joining,
            "join_error": st.join_error,
            "notice": st.notice,
            "starting": st.starting,
            "start_error": st.start_error,
            "proxy_error": st.proxy_error,
        });
        drop(st);

        let phase = match (joined, f.gw_started(active_gw)) {
            (None, _) => "join",
            (Some(_), false) => "welcome",
            (Some(_), true) => "main",
        };
        let hint_gateway = hint
            .as_deref()
            .and_then(|l| join::parse_link(l).ok())
            .map(|(g, _)| g);
        let connected = link.as_ref().is_some_and(|l| l.connected());
        let active_hosted = f.gw_hosted(active_gw);
        let unresolved_hosted = active_hosted.keys().any(|id| {
            !link
                .as_ref()
                .and_then(|l| l.hosted.state(id))
                .is_some_and(|s| s.state == "revoked")
        });
        let gateways: Vec<Value> = home
            .gateways
            .iter()
            .map(|gid| {
                let is_active = home.active_gateway.as_ref() == Some(gid);
                let is_active_gw = is_active && mode == Mode::Gateway;
                let gp = config::gateway_paths(&self.paths, gid)
                    .unwrap_or_else(|_| self.paths.clone());
                let loaded = if is_active {
                    home.device.clone()
                } else {
                    config::joined(&gp)
                };
                match loaded {
                    Some(device) => {
                        let gw_unresolved = if is_active_gw {
                            unresolved_hosted
                        } else {
                            !f.gw_hosted(gid).is_empty()
                        };
                        json!({
                            "id": gid,
                            "gateway": device.gateway,
                            "gateway_host": host_of(&device.gateway),
                            "device_id": device.device_id,
                            "person": device.person,
                            "name": named(gid),
                            "shares": device.shares(),
                            "uses": device.uses(),
                            "started": f.gw_started(gid),
                            "active": is_active_gw,
                            "running": is_active_gw && session_active,
                            "connected": is_active_gw && connected,
                            "corrupt": false,
                            "unresolved_hosted": gw_unresolved,
                        })
                    }
                    None => {
                        let partial: Option<Device> = config::read_json(&gp.device());
                        let gw_url = partial.as_ref().map(|d| d.gateway.clone()).unwrap_or_default();
                        json!({
                            "id": gid,
                            "gateway": gw_url,
                            "gateway_host": if gw_url.is_empty() { "Gateway".into() } else { host_of(&gw_url) },
                            "device_id": partial.as_ref().map(|d| d.device_id.clone()).unwrap_or_default(),
                            "person": partial.as_ref().map(|d| d.person.clone()).unwrap_or_default(),
                            "name": named(gid),
                            "shares": false,
                            "uses": false,
                            "started": false,
                            "active": is_active_gw,
                            "running": false,
                            "connected": false,
                            "corrupt": true,
                            "unresolved_hosted": false,
                        })
                    }
                }
            })
            .collect();
        let gateway_summary = joined.map(|device| {
            json!({
                "id": active_gw,
                "gateway": device.gateway,
                "gateway_host": host_of(&device.gateway),
                "device_id": device.device_id,
                "person": device.person,
                "name": named(active_gw),
                "shares": device.shares(),
                "uses": device.uses(),
                "started": f.gw_started(active_gw),
                "running": session_active,
                "connected": connected,
            })
        });
        circle::extend(
            &mut v,
            json!({
                "version": config::version(),
                "phase": phase,
                "mode": mode.as_str(),
                "active_connection": f.active_connection.as_str(),
                "active_gateway": home.active_gateway,
                "active_circle": home.active_circle,
                "has_gateway": joined.is_some(),
                "corrupt_gateway": home.has_device && joined.is_none(),
                "unresolved_hosted": unresolved_hosted,
                "circle_configured": home.active_circle.is_some(),
                "circle_started": f.circle_started,
                "tray": tray.as_str(),
                "headline": headline,
                "hint_gateway": hint_gateway,
                "host_name": host_name,
                "my_name": f.my_name,
                "misplaced": misplaced(),
            }),
        );
        v["gateways"] = gateways.into();
        v["gateway_summary"] = gateway_summary.into();
        v["circles"] = circles.into();
        v["circle_summary"] = circle_summary.into();
        let now_s = config::now() as u64;
        let env_override = std::env::var("RELAY_UPDATE_URL").ok();
        let update_target = update_target_of(f, env_override.as_deref(), || {
            joined.map(|d| d.gateway.clone())
        });
        let update_overridden = std::env::var_os("RELAY_UPDATE_URL").is_some();
        v["settings"] = json!({
            "keep_fresh": f.keep_fresh,
            "update_source": f.update_source.as_str(),
            "update_url": f.update_url,
            "update_target": update_target,
            "update_host": update_target.as_deref().map(host_of),
            "update_overridden": update_overridden,
            "default_update_url": DEFAULT_UPDATE_URL,
            "default_update_host": host_of(DEFAULT_UPDATE_URL),
        });
        v["pending_revocations"] = json!(f
            .pending_revocations
            .iter()
            .map(|r| json!({
                "id": r.id,
                "gateway": r.gateway,
                "gateway_host": host_of(&r.gateway),
                "provider": r.provider,
                "provider_name": r.provider.name(),
                "account": r.account,
                "created_at": r.created_at,
                "expires_at": r.expires_at,
                "expired": now_s >= r.expires_at,
            }))
            .collect::<Vec<_>>());
        v["log_path"] = json!(self.log_path());
        // Mode-independent local discovery & app tooling so Circle and unjoined views have full
        // visibility into local logins, CLI installation, and the account skill (kept current
        // by boot()).
        v["skill"] = json!(crate::skill::dir(&self.paths).join("SKILL.md"));
        v["cli"] = cli_state();
        v["local_logins"] = json!(candidates
            .iter()
            .filter(|c| c.primary)
            .map(|c| json!({
                "id": c.id(),
                "primary": c.primary,
                "provider": c.folder.provider,
                "name": c.folder.provider.name(),
                "folder": c.folder.label(),
                "found": c.found,
                "email": c.identity.email,
                "plan": c.identity.plan,
            }))
            .collect::<Vec<_>>());
        if mode == Mode::Circle {
            let local: Option<config::Local> = config::read_json(&self.paths.local());
            let port = circle_port
                .or(local.as_ref().and_then(|l| l.port))
                .unwrap_or(config::SERVE_PORT);
            let circle_url = format!("http://127.0.0.1:{port}");
            v["proxy"] = json!({"url": circle_url, "running": glance.is_some()});
            if let Some(key) = local
                .map(|l| l.local_key)
                .filter(|k| k.starts_with("relay-local-"))
            {
                let one = |p: Provider| {
                    let a = account::account(&self.paths, p, &circle_url, &key);
                    json!({
                        "name": a.label(), "home": a.home, "home_env": a.home_env(),
                        "env": a.env, "command": a.command(), "launcher": format!("relay {}", p.as_str()),
                    })
                };
                v["accounts"] = json!({
                    "claude": one(Provider::Claude),
                    "codex": one(Provider::Codex),
                    "antigravity": one(Provider::Antigravity),
                });
                v["local_key"] = json!(key);
            }
            v["ui_status"] = json!(circle_ui);
            return v;
        }
        if matches!(
            mode,
            Mode::Conflict | Mode::CorruptCircle | Mode::CorruptGateway | Mode::Paused
        ) {
            v["ui_status"] = json!(if mode == Mode::Paused {
                "paused"
            } else {
                "attention"
            });
            if let Some(device) = joined {
                v["device"] = json!({
                    "id": active_gw,
                    "gateway": device.gateway,
                    "gateway_host": host_of(&device.gateway),
                    "device_id": device.device_id,
                    "person": device.person,
                    "name": named(active_gw),
                    "shares": device.shares(),
                    "uses": device.uses(),
                });
            }
            return v;
        }
        let (Some(device), Some((admin, owner))) = (joined, gateway_shares) else {
            v["ui_status"] = json!("setup");
            return v;
        };
        let welcome = link.as_ref().and_then(|l| l.welcome());
        let mut effective = serde_json::Map::new();
        for (p, ws) in &admin {
            let m: serde_json::Map<String, Value> = ws
                .keys()
                .map(|w| {
                    (
                        w.as_str().to_string(),
                        json!(logic::effective(&owner, &admin, *p, *w)),
                    )
                })
                .collect();
            effective.insert(p.as_str().into(), Value::Object(m));
        }
        // The primary logins share one donor, so its page is made once.
        let page = donor
            .as_ref()
            .map(|d| d.page_state())
            .unwrap_or(Value::Null);
        let login_list: Vec<Value> = if device.shares() {
            candidates.iter().map(|c| {
                let p = c.folder.provider;
                let id = c.id();
                let active = if c.primary {
                    donor.as_ref().filter(|d| d.providers.contains(&p))
                } else {
                    link.as_ref().and_then(|l| l.accounts.get(&id))
                };
                let account_owner = if c.primary {
                    owner.clone()
                } else {
                    active.map_or_else(|| {
                        let path = Donor::account_owner_path(&self.paths, &c.folder);
                        let data = config::read_json(&path).unwrap_or(Value::Null);
                        policy::clean_owner(&data)
                    }, |d| d.owner())
                };
                let extra = active.filter(|_| !c.primary).map(|d| d.page_state());
                let none = Value::Null;
                let state = match active {
                    Some(_) => extra.as_ref().unwrap_or(&page),
                    None => &none,
                };
                let mut account_view = state["view"]["providers"][p.as_str()].clone();
                if account_view.is_object() && state["view"]["paused_by"] == "admin" {
                    account_view["state"] = json!("paused");
                }
                let identity = active.map_or_else(|| c.identity.clone(), |d| d.logins.identity(p));
                let enabled = if c.primary {
                    !f.disabled_defaults.contains(&p)
                } else {
                    f.shared_folders.contains(&c.folder)
                };
                let shares: serde_json::Map<String, Value> = admin
                    .get(&p)
                    .into_iter()
                    .flat_map(|windows| windows.keys())
                    .map(|w| (w.as_str().into(), json!(logic::effective(&account_owner, &admin, p, *w))))
                    .collect();
                let hosted=link.as_ref().and_then(|l|l.hosted.state(&id));
                let shares=hosted.as_ref().map_or(Value::Object(shares),|h|json!({"5h":h.owner.five_hour,"week":h.owner.week}));
                json!({
                    "direct": active_hosted.contains_key(&id), "hosted":hosted, "wipe_pending": active_hosted.get(&id).is_some_and(|c|c.pending),
                    "id": id, "primary": c.primary, "provider": p, "name": p.name(),
                    "folder": c.folder.label(), "duplicates": c.duplicates,
                    "found": c.found, "email": identity.email, "plan": identity.plan,
                    "expires": active.and_then(|d| d.logins.expiry(p)),
                    "renew_failed": state["renew_failed"].as_array().is_some_and(|a| a.iter().any(|r| r == p.as_str())),
                    "shared": admin.contains_key(&p), "enabled": enabled,
                    "shares": shares,
                    "quota": if p == Provider::Antigravity {
                        active.and_then(|d| d.antigravity_usage()).map(|reading| {
                            json!({"groups": reading.quota.groups, "buckets": reading.quota.buckets, "stale": config::now() - reading.read_at >= provider::antigravity::FRESH_SECONDS})
                        })
                    } else {
                        None
                    },
                    "view": account_view,
                })
            }).collect()
        } else {
            Vec::new()
        };
        let store = usage::seen(&self.paths);
        let last_served = page["history"]
            .as_array()
            .and_then(|h| h.first())
            .map(|e| e["at"].clone());
        v["device"] = json!({
            "id": active_gw,
            "gateway": device.gateway, "gateway_host": host_of(&device.gateway),
            "device_id": device.device_id,
            "person": welcome.as_ref().map(|w| w.person.clone()).unwrap_or(device.person.clone()),
            "name": named(active_gw),
            "shares": device.shares(), "uses": device.uses(),
        });
        let any_ready_login = login_list.iter().any(|l| {
            l["found"].as_bool().unwrap_or(false) && l["enabled"].as_bool().unwrap_or(false)
        });
        v["connected"] = json!(connected);
        v["unresolved_hosted"] = json!(unresolved_hosted);
        v["ui_status"] = json!(match tray {
            logic::Tray::Offline => "offline",
            logic::Tray::Paused => "paused",
            logic::Tray::Attention => "attention",
            logic::Tray::Sharing if !connected => "connecting",
            logic::Tray::Sharing if device.shares() && !any_ready_login => "connected_no_logins",
            logic::Tray::Sharing if device.shares() => "sharing",
            logic::Tray::Sharing => "ready",
        });
        v["hosted_access"] = json!(welcome.as_ref().and_then(|w| w.hosted_access.as_ref()));
        v["welcomed"] = json!(welcome.is_some());
        v["offline_for"] = json!(status.offline_for.as_secs());
        v["fatal"] = json!(link.as_ref().and_then(|l| l.fatal()).map(|f| f.message()));
        v["warning"] = json!(welcome.as_ref().and_then(|w| w.warning.clone()));
        // The read-only pool view while the admin shows the pool in the apps; null otherwise.
        v["pool"] = json!(link.as_ref().and_then(|l| l.pool()).flatten());
        // Slack alerts for this person (null from a gateway without them), and the notices
        // that ask the person to do something.
        v["alerts"] = json!(welcome.as_ref().and_then(|w| w.alerts.clone()));
        v["notices"] = json!(link
            .as_ref()
            .map(|l| l.notices())
            .unwrap_or_default()
            .iter()
            .map(|n| json!({"kind": n.kind, "text": n.text, "at": n.at}))
            .collect::<Vec<_>>());
        v["upgrade"] = json!(match link.as_ref().and_then(|l| l.fatal()) {
            Some(Fatal::Upgrade(min)) => Some(min),
            _ => None,
        });
        v["admin"] = shares_json(&admin);
        v["effective"] = Value::Object(effective);
        v["owner"] = owner.to_json();
        v["paused"] = json!(status.paused_by_owner);
        v["paused_by_admin"] = json!(status.paused_by_admin);
        v["logins"] = json!(login_list);
        v["donor_view"] = page["view"].clone();
        v["sharing"] = json!(donor.is_some());
        v["served_today"] = json!(store.served_since(midnight));
        v["used_today"] = json!(store.used_since(midnight));
        v["used_total"] = json!(store.totals);
        v["last_served"] = json!(last_served);
        let local: Option<config::Local> = config::read_json(&self.paths.local());
        let recorded_port = local.as_ref().and_then(|l| l.port);
        v["proxy"] = match &served {
            Some(s) => json!({"url": s.url, "running": true, "external": false}),
            None => {
                let port = recorded_port.unwrap_or(config::SERVE_PORT);
                let external = recorded_port.is_some_and(|p| p != config::SERVE_PORT);
                json!({
                    "url": format!("http://127.0.0.1:{port}"),
                    "running": false,
                    "external": external,
                })
            }
        };
        // The relay account for other apps, as `relay account` gives it: from this app's
        // proxy, or the key and port another proxy of this home (`relay serve`) recorded.
        let proxy = served
            .as_ref()
            .map(|s| (s.url.clone(), s.key.clone()))
            .or_else(|| {
                let l = local.filter(|l| l.local_key.starts_with("relay-local-"))?;
                let port = recorded_port.unwrap_or(config::SERVE_PORT);
                Some((format!("http://127.0.0.1:{port}"), l.local_key))
            });
        if let (true, Some((url, key))) = (device.uses(), proxy) {
            let one = |p: Provider| {
                let a = account::account(&self.paths, p, &url, &key);
                json!({
                    "name": a.label(), "home": a.home, "home_env": a.home_env(),
                    "env": a.env, "command": a.command(), "launcher": format!("relay {}", p.as_str()),
                })
            };
            v["accounts"] = json!({
                "claude": one(Provider::Claude),
                "codex": one(Provider::Codex),
                "antigravity": one(Provider::Antigravity),
            });
            v["local_key"] = json!(key);
        }
        v
    }

    /// `relay account check` for the window: each step to the gateway, both agents, Codex as
    /// `client_name` when the person picked an app that sends its own. No model call.
    pub async fn account_check(&self, client_name: Option<String>) -> Value {
        let name = client_name.filter(|n| !n.trim().is_empty() && n.len() <= 64);
        let mut agents = vec![Provider::Claude, Provider::Codex];
        let include_antigravity =
            self.lock().session.as_ref().is_none_or(|s| {
                s.link.welcome().is_none() || s.link.supports(Provider::Antigravity)
            });
        if include_antigravity {
            agents.push(Provider::Antigravity);
        }
        account::check(&self.paths, None, &agents, name.as_deref())
            .await
            .to_json()
    }

    /// Turns the local proxy on again: in Circle mode starts the circle; in Gateway mode restarts
    /// a session without its proxy or starts one.
    pub async fn retry_proxy(self: &Arc<Self>) -> Result<(), String> {
        if crate::circle::detect_mode(&self.paths) == crate::circle::Mode::Circle {
            self.circle(json!({"op": "start"})).await?;
            return Ok(());
        }
        let running = {
            let st = self.lock();
            st.session.as_ref().map(|s| s.served.is_some())
        };
        if running == Some(true) {
            return Ok(());
        }
        if running == Some(false) {
            self.stop().await;
        }
        self.start_session().await
    }

    /// "Send logs": uploads the app's log and a short info file to the gateway for the admin
    /// (over the running session's link). Returns the text for the person. Without a gateway
    /// session or when the upload fails, the zip is saved on this computer instead.
    pub async fn send_logs(&self) -> Result<String, String> {
        if self.joined().is_none() {
            let path = self.collect_logs()?;
            return Ok(format!("Saved diagnostic logs to {}.", path.display()));
        }
        let link = self.lock().session.as_ref().map(|s| s.link.clone());
        let failed = match link {
            Some(link) => match link.send_logs().await {
                Ok(id) => {
                    return Ok(format!(
                        "Sent to your relay admin ({id}). They can download it from the dashboard."
                    ))
                }
                Err(e) => e,
            },
            None => "The app is not connected to the relay.".to_string(),
        };
        let path = self.collect_logs()?;
        Ok(format!(
            "{failed} Saved to {} instead; send this file to your admin.",
            path.display()
        ))
    }

    /// "Ask donors to come online": the gateway posts to the relay's Slack channel. Returns
    /// the gateway's answer, `{"outcome", "retry_at", "muted_until"}`, which the window words
    /// in local time.
    pub async fn ask_donors(&self) -> Result<Value, String> {
        let link = self.lock().session.as_ref().map(|s| s.link.clone());
        let Some(link) = link else {
            return Err("The app is not connected to the relay.".into());
        };
        let r = link.ask_donors().await?;
        Ok(json!({"outcome": r.outcome, "retry_at": r.retry_at, "muted_until": r.muted_until}))
    }

    /// The app's log and a short info file in one zip, saved on this computer.
    /// Uploading it to the gateway comes later (build plan M6).
    pub fn collect_logs(&self) -> Result<PathBuf, String> {
        let log = std::fs::read(self.log_path()).unwrap_or_default();
        let zip = crate::logs::archive(&log);
        let dir = downloads_dir().unwrap_or_else(|| self.paths.logs());
        let stamp = config::now() as u64;
        let path = dir.join(format!("agent-relay-logs-{stamp}.zip"));
        config::private_write(&path, &zip).map_err(|e| format!("Cannot save the logs: {e}"))?;
        crate::say("logs collected for sending");
        Ok(path)
    }
}

fn shares_json(s: &Shares) -> Value {
    let m: serde_json::Map<String, Value> = s
        .iter()
        .map(|(p, ws)| {
            let w: serde_json::Map<String, Value> = ws
                .iter()
                .map(|(w, v)| (w.as_str().to_string(), json!(v)))
                .collect();
            (p.as_str().to_string(), Value::Object(w))
        })
        .collect();
    Value::Object(m)
}

/// The agents the admin shares; all of them while that is not known.
fn agents_of(admin: &Shares) -> Vec<Provider> {
    if admin.is_empty() {
        return Provider::ALL.to_vec();
    }
    admin.keys().copied().collect()
}

/// The tray state's inputs without a gateway. `live`: the circle that runs, if any.
fn local_status(mode: Mode, live: Option<&Glance>) -> logic::Status {
    let mut status = logic::Status::default();
    match (mode, live) {
        (Mode::Conflict | Mode::CorruptCircle | Mode::CorruptGateway, _) => status.fatal = true,
        (Mode::Paused, _) => status.paused_by_owner = true,
        (Mode::Circle, Some(live)) => {
            status.running = true;
            status.shares = live.shares;
            status.paused_by_owner = live.shares && live.paused;
        }
        _ => {}
    }
    status
}

/// The tray's first line without a gateway. `live`: the circle that runs, if any.
fn local_headline(home: &Home, live: Option<&Glance>) -> String {
    match (home.mode, live) {
        (Mode::Conflict, _) => "Both gateway and circle profiles exist · choose one".into(),
        (Mode::CorruptCircle, _) => "Saved circle state is unreadable · reset in Circle".into(),
        (Mode::CorruptGateway, _) => {
            "Saved gateway credentials are incomplete · reset in Team Gateway".into()
        }
        (Mode::Paused, _) => "Paused · pick a workspace to resume".into(),
        (Mode::Circle, Some(live)) => {
            let state = match live {
                Glance { shares: false, .. } => "Ready",
                Glance { paused: true, .. } => "Paused",
                Glance { ready: false, .. } => "No logins ready",
                _ => "Sharing",
            };
            let suffix = if live.external { " (CLI)" } else { "" };
            format!("{} · {state}{suffix}", live.name)
        }
        (Mode::Circle, None) => {
            let name = home.circle.as_ref().map(|c| c.name());
            format!("{} · Stopped", name.unwrap_or("Private circle"))
        }
        (Mode::None | Mode::Gateway, _) => {
            "Choose a Gateway or Private Circle to get started".into()
        }
    }
}

/// The `ui_status` of a circle, from its page while it runs.
fn circle_ui_status(page: Option<&Value>, live: Option<&Glance>) -> &'static str {
    let (Some(page), Some(live)) = (page, live) else {
        return "stopped";
    };
    if !live.shares {
        return "ready";
    }
    let list = |key: &str| page[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let accounts = list("accounts");
    let mut enabled = accounts.iter().filter(|a| a["enabled"] == true).peekable();
    let all_accounts_paused = enabled.peek().is_some() && enabled.all(|a| a["paused"] == true);
    if live.paused || all_accounts_paused {
        return "paused";
    }
    let offering = !list("offering_providers").is_empty();
    let any = |state: &str| accounts.iter().any(|a| a["state"] == state);
    let limited = |a: &Value| a["enabled"] == true && a["state"] == "limited";
    // Nobody may use what is shared yet, so nothing is offered to anyone, whatever the logins
    // could take: not a limit, only friends to approve.
    let consumer = |p: &Value| p["approved"] == true && p["may_consume"] == true;
    if !offering && any("benched") {
        "benched"
    } else if !offering && accounts.iter().any(limited) {
        "limited"
    } else if !offering && any("duplicate") {
        "duplicate"
    } else if live.ready && !list("peers").iter().any(consumer) {
        "awaiting_friends"
    } else if !offering && live.ready {
        "limited"
    } else if !live.ready {
        "connected_no_logins"
    } else {
        "sharing"
    }
}

/// Whether the person here paused every agent there is to share.
fn all_paused((admin, owner): &(Shares, Owner)) -> bool {
    let agents = agents_of(admin);
    !agents.is_empty() && agents.iter().all(|p| owner.paused.contains(p))
}

/// Where updates come from: `RELAY_UPDATE_URL` (`env_override`) first, then the saved choice.
fn update_target_of(
    f: &AppFile,
    env_override: Option<&str>,
    gateway: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return None;
        }
        if trimmed.eq_ignore_ascii_case("gateway") {
            return gateway();
        }
        if trimmed.eq_ignore_ascii_case("official") {
            return Some(DEFAULT_UPDATE_URL.trim_end_matches('/').to_string());
        }
        return clean_update_url(trimmed).ok();
    }
    match f.update_source {
        UpdateSource::Official => Some(DEFAULT_UPDATE_URL.trim_end_matches('/').to_string()),
        UpdateSource::Gateway => gateway(),
        UpdateSource::Custom => clean_update_url(&f.update_url).ok(),
        UpdateSource::Off => None,
    }
}

/// `relay.example.com` from `https://relay.example.com/base`.
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest).to_string()
}

fn downloads_dir() -> Option<PathBuf> {
    let home = config::home_dir();
    let d = std::env::var_os("XDG_DOWNLOAD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("Downloads"));
    d.is_dir().then_some(d)
}

/// macOS: the app runs from its disk image, or from a copy macOS moved to a random read-only
/// folder (App Translocation: a quarantined app that Finder did not move, such as one copied
/// in Terminal). From there updates cannot replace it, and start at login and the `relay`
/// command would point at a folder that goes away, so the window asks to move it first.
pub fn misplaced() -> bool {
    cfg!(target_os = "macos")
        && std::env::current_exe()
            .map(|p| misplaced_path(&p))
            .unwrap_or(false)
}

fn misplaced_path(exe: &std::path::Path) -> bool {
    let s = exe.to_string_lossy();
    s.starts_with("/Volumes/") || s.contains("/AppTranslocation/")
}

/// The `relay` command: on the PATH (the .deb puts it in /usr/bin), or shipped next to the
/// app (the AppImage) and not installed yet.
pub fn cli_state() -> Value {
    #[cfg(windows)]
    if let Some(v) = windows_cli_state() {
        return v;
    }
    // macOS: apps do not see the Terminal's PATH, so look where the app puts the command.
    if let Some(to) = mac_cli_link().filter(|p| p.exists()) {
        return json!({"installed": true, "path": to});
    }
    if let Some(p) = launch::which("relay") {
        return json!({"installed": true, "path": p});
    }
    let target = mac_cli_link().or_else(|| user_bin().map(|d| d.join("relay")));
    json!({"installed": false, "bundled": bundled_cli().is_some(), "target": target})
}

/// macOS: where the `relay` command goes, `/usr/local/bin/relay` (on the Terminal's PATH from
/// /etc/paths), or `RELAY_CLI_DIR` (tests). None elsewhere.
fn mac_cli_link() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let dir = std::env::var_os("RELAY_CLI_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/local/bin"));
    Some(dir.join("relay"))
}

/// The `relay` shipped with the app: next to it, or on Windows in its own `bin` folder (so the
/// PATH entry for it names no other program of the app, such as its uninstaller).
fn bundled_cli() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let p = if cfg!(windows) {
        dir.join("bin").join("relay.exe")
    } else {
        dir.join("relay")
    };
    p.is_file().then_some(p)
}

fn user_bin() -> Option<PathBuf> {
    Some(config::home_dir().join(".local").join("bin"))
}

/// Windows: the bundled `relay` is installed when its folder is on the user's PATH (in the
/// registry; this process keeps the PATH it started with). Read at most every 10 s, since the
/// window asks on every redraw. None when this copy has no bundled command.
#[cfg(windows)]
static ON_PATH: Mutex<Option<(std::time::Instant, bool)>> = Mutex::new(None);

#[cfg(windows)]
fn windows_cli_state() -> Option<Value> {
    use std::time::Instant;
    let from = bundled_cli()?;
    let dir = from.parent()?;
    let mut seen = ON_PATH.lock().unwrap_or_else(|e| e.into_inner());
    let on = match *seen {
        Some((at, on)) if at.elapsed() < Duration::from_secs(10) => on,
        _ => {
            // Only a real look starts the 10 s again. A window that asks every second would
            // otherwise never see a change.
            let on = crate::windows::on_user_path(dir);
            *seen = Some((Instant::now(), on));
            on
        }
    };
    Some(if on {
        json!({"installed": true, "path": from,
            "note": "Terminals and apps opened before it was installed need a restart to find it."})
    } else {
        json!({"installed": false, "bundled": true, "target": dir})
    })
}

/// Windows: puts the bundled `relay`'s folder on the user's PATH (HKCU\Environment), which
/// new terminals pick up. The uninstaller takes it off again.
#[cfg(windows)]
fn install_windows_cli(from: &std::path::Path) -> Result<PathBuf, String> {
    let dir = from.parent().ok_or("No folder for the relay command.")?;
    crate::windows::add_to_path(dir)
        .map_err(|e| format!("Cannot add the relay command to your PATH: {e}"))?;
    *ON_PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(), true));
    Ok(from.to_path_buf())
}

impl Engine {
    /// [`install_cli`], remembered in `app.json`.
    pub fn install_cli(&self) -> Result<PathBuf, String> {
        let to = install_cli()?;
        self.update_app(|f| {
            f.relay_command = true;
            Ok(())
        })?;
        Ok(to)
    }
}

/// Windows: the relay command's folder back on the user's PATH, after a reinstall.
#[cfg(windows)]
fn restore_windows_cli() {
    let Some(dir) = bundled_cli().and_then(|p| p.parent().map(PathBuf::from)) else {
        return;
    };
    match crate::windows::add_to_path(&dir) {
        Ok(true) => crate::say("the relay command is on the PATH again"),
        Ok(false) => {}
        Err(e) => crate::say(&format!("✗ cannot put the relay command on the PATH: {e}")),
    }
}

/// Installs the bundled `relay`: on macOS a link to it in `/usr/local/bin` (see
/// [`install_mac_cli`]); on Windows its folder on the user's PATH; elsewhere a copy in
/// `~/.local/bin` (for the AppImage, which installs nothing).
pub fn install_cli() -> Result<PathBuf, String> {
    let from = bundled_cli().ok_or("This copy of the app has no relay command to install.")?;
    if cfg!(windows) {
        #[cfg(windows)]
        return install_windows_cli(&from);
    }
    if let Some(to) = mac_cli_link() {
        return install_mac_cli(&from, &to).map(|_| to);
    }
    let dir = user_bin().ok_or("No home folder.")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let to = dir.join("relay");
    let tmp = dir.join(".relay.tmp");
    std::fs::copy(&from, &tmp).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, &to).map_err(|e| e.to_string())?;
    Ok(to)
}

/// macOS: a symbolic link `to` → the `relay` inside the app, so an update of the app updates
/// the command too. Made directly when the folder is writable, else by
/// `do shell script … with administrator privileges`, which shows macOS's own password
/// prompt. The paths go to the script as arguments (`quoted form of`), never into its text.
fn install_mac_cli(from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
    let dir = to.parent().ok_or("No folder for the relay command.")?;
    let direct = std::fs::create_dir_all(dir).and_then(|_| {
        let tmp = dir.join(".relay.tmp");
        let _ = std::fs::remove_file(&tmp);
        #[cfg(unix)]
        std::os::unix::fs::symlink(from, &tmp)?;
        std::fs::rename(&tmp, to)
    });
    match direct {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() != std::io::ErrorKind::PermissionDenied => return Err(e.to_string()),
        Err(_) => {}
    }
    let script = [
        "on run argv",
        "do shell script \"/bin/mkdir -p \" & quoted form of item 1 of argv & \" && /bin/ln -sfn \" & quoted form of item 2 of argv & \" \" & quoted form of item 3 of argv with prompt \"Agent Relay wants to install the relay command.\" with administrator privileges",
        "end run",
    ];
    let mut cmd = std::process::Command::new("/usr/bin/osascript");
    for line in script {
        cmd.args(["-e", line]);
    }
    let out = cmd
        .arg(dir)
        .arg(from)
        .arg(to)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("Cannot ask for the password: {e}"))?;
    if out.status.success() && to.exists() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    if why.contains("-128") {
        return Err("Not installed: the password prompt was cancelled.".into());
    }
    Err(format!("Cannot install the relay command: {}", why.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    static CIRCLE_PORT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// The paths seen on macOS 26: run from the mounted dmg, and from a translocated copy.
    #[test]
    fn a_disk_image_or_translocated_copy_is_misplaced() {
        let p = std::path::Path::new;
        assert!(misplaced_path(p(
            "/Volumes/Agent Relay/Agent Relay.app/Contents/MacOS/agent-relay"
        )));
        assert!(misplaced_path(p("/private/var/folders/p7/f_99/T/AppTranslocation/E1740D56-15CA/d/Agent Relay.app/Contents/MacOS/agent-relay")));
        assert!(!misplaced_path(p(
            "/Applications/Agent Relay.app/Contents/MacOS/agent-relay"
        )));
        assert!(!misplaced_path(p(
            "/Users/sam/Applications/Agent Relay.app/Contents/MacOS/agent-relay"
        )));
    }

    /// macOS: the link goes straight into a writable folder (no prompt) and follows the app.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_relay_command_is_a_link_into_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("Agent Relay.app/Contents/MacOS/relay");
        std::fs::create_dir_all(from.parent().unwrap()).unwrap();
        std::fs::write(&from, "#!/bin/sh\n").unwrap();
        let to = dir.path().join("bin/relay");
        install_mac_cli(&from, &to).unwrap();
        assert_eq!(std::fs::read_link(&to).unwrap(), from);
        install_mac_cli(&from, &to).unwrap(); // again: replaces the link
        assert_eq!(std::fs::read_link(&to).unwrap(), from);
    }

    #[test]
    fn hosts_from_gateway_urls() {
        assert_eq!(host_of("https://relay.example.com"), "relay.example.com");
        assert_eq!(host_of("http://127.0.0.1:14787/base"), "127.0.0.1:14787");
    }

    #[test]
    fn app_file_defaults_keep_logins_fresh() {
        let f: AppFile = serde_json::from_str("{}").unwrap();
        assert!(f.keep_fresh && !f.started);
        assert!(AppFile::default().keep_fresh);
    }

    /// Pause and share changes before Start land in owner.json, keep the page key, and a
    /// share is never saved above the admin's (no admin caps known: nothing to set).
    #[tokio::test]
    async fn owner_changes_before_start_go_to_owner_json() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        config::write_json(&paths.owner(), &json!({"key": "k".repeat(30)})).unwrap();
        let e = Engine::new(paths.clone());
        e.set_paused(true).unwrap();
        assert!(e.paused());
        let saved: Value = config::read_json(&paths.owner()).unwrap();
        assert_eq!(saved["key"], "k".repeat(30));
        assert_eq!(saved["paused"], json!(["antigravity", "claude", "codex"]));
        assert!(e.set_share("claude", "5h", 5.0).is_err());
        e.set_paused(false).unwrap();
        assert!(!e.paused());
        let v = e.view(0.0);
        assert_eq!(v["phase"], "join");
        assert_eq!(v["tray"], "attention");
    }

    #[tokio::test]
    async fn leave_relay_clears_membership_and_returns_to_join() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let key = protocol::DeviceKey::generate();
        let device = Device {
            gateway: "https://old-gateway.example.com".into(),
            device_id: "dev_old".into(),
            person: "Alice".into(),
            roles: vec![
                protocol::messages::Role::Shares,
                protocol::messages::Role::Uses,
            ],
            own_donor: None,
        };
        config::write_json(&paths.device(), &device).unwrap();
        config::save_key(&paths.key(), &key).unwrap();
        config::write_json(&paths.owner(), &json!({"paused": ["claude"]})).unwrap();
        let e = Engine::new(paths.clone());
        let mut f = e.app_file();
        f.started = true;
        f.name = "Old Mac".into();
        f.disabled_defaults = vec![Provider::Codex];
        f.keep_fresh = false;
        f.relay_command = true;
        e.save_app_file(&f).unwrap();
        assert_eq!(
            e.gateway().as_deref(),
            Some("https://old-gateway.example.com")
        );

        e.leave_relay().await.unwrap();

        assert!(e.gateway().is_none());
        assert!(!paths.device().exists());
        assert!(!paths.key().exists());
        assert!(!paths.owner().exists());
        let after = e.app_file();
        assert!(!after.started);
        assert!(after.name.is_empty());
        assert!(after.hosted.is_empty());
        assert!(after.disabled_defaults.is_empty());
        assert!(after.shared_folders.is_empty());
        assert!(!after.keep_fresh);
        assert!(after.relay_command);
        let v = e.view(0.0);
        assert_eq!(v["phase"], "join");
    }

    #[test]
    fn update_source_defaults_to_official_and_is_configurable() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let e = Engine::new(paths.clone());

        assert_eq!(
            e.update_target_with_env(None).as_deref(),
            Some(DEFAULT_UPDATE_URL.trim_end_matches('/'))
        );

        // Switching to gateway before joining yields None; joining enables it.
        e.set_update_source("gateway", None).unwrap();
        assert_eq!(e.update_target_with_env(None), None);
        let key = protocol::DeviceKey::generate();
        let device = Device {
            gateway: "https://team.example.com".into(),
            device_id: "dev_1".into(),
            person: "Alice".into(),
            roles: vec![protocol::messages::Role::Uses],
            own_donor: None,
        };
        config::write_json(&paths.device(), &device).unwrap();
        config::save_key(&paths.key(), &key).unwrap();
        assert_eq!(
            e.update_target_with_env(None).as_deref(),
            Some("https://team.example.com")
        );

        // Custom requires https (or loopback http for tests) and rejects credentials/query.
        assert!(e
            .set_update_source("custom", Some("http://evil.example.com".into()))
            .is_err());
        assert!(e
            .set_update_source("custom", Some("https://u:p@mirror.example.com".into()))
            .is_err());
        e.set_update_source("custom", Some("https://releases.corp.example/app/".into()))
            .unwrap();
        assert_eq!(
            e.update_target_with_env(None).as_deref(),
            Some("https://releases.corp.example/app")
        );

        // Off disables checks; env override takes precedence over saved settings.
        e.set_update_source("off", None).unwrap();
        assert_eq!(e.update_target_with_env(None), None);
        assert_eq!(
            e.update_target_with_env(Some("https://override.example.com/"))
                .as_deref(),
            Some("https://override.example.com")
        );
        assert_eq!(e.update_target_with_env(Some("off")), None);
        assert_eq!(
            e.update_target_with_env(Some("gateway")).as_deref(),
            Some("https://team.example.com")
        );
    }

    #[tokio::test]
    async fn offline_leave_preserves_pending_hosted_revocation_without_leaking_link_in_view() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let key = protocol::DeviceKey::generate();
        let device = Device {
            gateway: "https://relay.example.com".into(),
            device_id: "dev_hosted".into(),
            person: "Alice".into(),
            roles: vec![protocol::messages::Role::Shares],
            own_donor: None,
        };
        config::write_json(&paths.device(), &device).unwrap();
        config::save_key(&paths.key(), &key).unwrap();
        let consent: crate::hosted::Consent = serde_json::from_value(json!({
            "version": 1,
            "gateway": "https://relay.example.com",
            "device": "dev_hosted",
            "provider": "codex",
            "account": null,
            "identity": "acct_1",
            "nonce": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "seconds": 3600,
            "pending": true
        }))
        .unwrap();
        let e = Engine::new(paths.clone());
        let mut f = e.app_file();
        f.started = true;
        f.hosted.insert("codex-primary".into(), consent);
        e.save_app_file(&f).unwrap();

        let before = e.view(0.0);
        assert_eq!(before["unresolved_hosted"], true);

        e.leave_relay().await.unwrap();

        assert!(!paths.device().exists());
        assert!(!paths.key().exists());
        let after = e.view(0.0);
        assert_eq!(after["phase"], "join");
        let list = after["pending_revocations"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["id"], "codex-primary");
        assert_eq!(list[0]["gateway_host"], "relay.example.com");
        // Secret owner link is never serialized into routine `view` snapshots.
        assert!(list[0].get("owner_link").is_none());

        let link = e.pending_revocation_link("codex-primary").unwrap();
        assert!(link.starts_with("https://relay.example.com/owner#"));

        e.dismiss_revocation("codex-primary").unwrap();
        assert!(e.view(0.0)["pending_revocations"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    /// The page and the tray keep what they parsed, and still show every edit at the next look.
    #[tokio::test]
    async fn a_file_edited_by_someone_else_shows_at_once() {
        let _port = CIRCLE_PORT_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let e = Engine::new(paths.clone());
        e.circle(json!({"op": "create", "name": "Studio"}))
            .await
            .unwrap();
        e.circle(json!({"op": "stop"})).await.unwrap();
        crate::stamp::settle();

        let shown = || {
            let v = e.view(0.0);
            assert_eq!(v["headline"], e.headline(), "the window and the tray agree");
            assert_eq!(v["circles"][0]["name"], v["circle_summary"]["name"]);
            assert_eq!(v["circle_summary"]["paused"], e.paused());
            (v["headline"].as_str().unwrap().to_string(), e.paused())
        };
        let told = |name: &str, paused| (format!("{name} · Stopped"), paused);
        assert_eq!(shown(), told("Studio", false));
        let kept = || circle::saved(&paths, "default").unwrap();
        let before = kept();
        assert_eq!(shown(), told("Studio", false));
        assert!(Arc::ptr_eq(&before, &kept()), "unchanged: not parsed again");

        // Edited in place, to the same size, by another program.
        let file = paths.home.join("circle.json");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("Studio", "Office")).unwrap();
        assert_eq!(shown(), told("Office", false));
        assert!(text.contains("\"paused\": false"));
        let text = text.replace("\"paused\": false", "\"paused\": true");
        std::fs::write(&file, &text).unwrap();
        assert_eq!(shown(), told("Studio", true));

        // Damaged, repaired and removed, and the mode follows.
        crate::stamp::settle();
        assert_eq!(shown(), told("Studio", true));
        std::fs::write(&file, "{").unwrap();
        assert_eq!(e.view(0.0)["mode"], "corrupt_circle");
        assert!(e.status().fatal);
        config::private_write(&file, text.as_bytes()).unwrap();
        assert_eq!(shown(), told("Studio", true));
        e.update_app(|f| {
            f.active_connection = ActiveConnection::Paused;
            Ok(())
        })
        .unwrap();
        assert_eq!(e.view(0.0)["mode"], "paused");
        assert!(e.status().paused_by_owner);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(e.view(0.0)["mode"], "none");
        assert_eq!(e.view(0.0)["circles"], json!([]));
    }

    #[tokio::test]
    async fn conflict_detection_and_resolution_preserves_both_profiles() {
        let _port = CIRCLE_PORT_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let e = Engine::new(paths.clone());
        // Create a valid circle first, then reset app.json active_connection to Auto and write a
        // valid gateway device to simulate an ambiguous home with both profiles.
        let created = e
            .circle(json!({"op": "create", "name": "Studio"}))
            .await
            .unwrap();
        assert_eq!(created["name"], "Studio");
        e.circle(json!({"op": "stop"})).await.unwrap();
        let key = protocol::DeviceKey::generate();
        let device = Device {
            gateway: "https://relay.example.com".into(),
            device_id: "dev_1".into(),
            person: "Alice".into(),
            roles: vec![protocol::messages::Role::Uses],
            own_donor: None,
        };
        config::write_json(&paths.device(), &device).unwrap();
        config::save_key(&paths.key(), &key).unwrap();
        let mut f = e.app_file();
        f.active_connection = ActiveConnection::Auto;
        e.save_app_file(&f).unwrap();

        assert_eq!(
            crate::circle::detect_mode(&paths),
            crate::circle::Mode::Conflict
        );
        assert!(crate::circle::device(&paths).is_err());

        let v = e.view(0.0);
        assert_eq!(v["mode"], "conflict");
        assert_eq!(v["ui_status"], "attention");

        // Resolving chooses Gateway as active while preserving the saved Circle profile.
        e.resolve_conflict("gateway").await.unwrap();
        assert_eq!(
            crate::circle::detect_mode(&paths),
            crate::circle::Mode::Gateway
        );
        assert!(paths.home.join("circle.json").exists());
        assert!(paths.device().exists());
        e.stop().await;
    }

    #[tokio::test]
    async fn multi_circle_and_gateway_switching_is_mutually_exclusive_and_preserves_profiles() {
        let _port = CIRCLE_PORT_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let key = protocol::DeviceKey::generate();
        let device = Device {
            gateway: "https://team.example.com".into(),
            device_id: "dev_gw".into(),
            person: "Alice".into(),
            roles: vec![protocol::messages::Role::Uses],
            own_donor: None,
        };
        config::write_json(&paths.device(), &device).unwrap();
        config::save_key(&paths.key(), &key).unwrap();

        let e = Engine::new(paths.clone());
        // Create Circle 1 while Gateway is saved -> Gateway stops & stays saved, Circle 1 activates.
        let c1 = e
            .circle(json!({"op": "create", "name": "Circle One", "new": true}))
            .await
            .unwrap();
        let c1_id = c1["circle_id"].as_str().unwrap().to_string();
        assert_eq!(c1["name"], "Circle One");
        assert_eq!(e.view(0.0)["mode"], "circle");
        assert_eq!(e.view(0.0)["has_gateway"], true);
        assert!(paths.device().exists());

        // Create Circle 2 -> Circle 1 stops & stays saved, Circle 2 activates.
        let c2 = e
            .circle(json!({"op": "create", "name": "Circle Two", "new": true}))
            .await
            .unwrap();
        let c2_id = c2["circle_id"].as_str().unwrap().to_string();
        assert_ne!(c1_id, c2_id);
        let v = e.view(0.0);
        let list = v["circles"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(
            list.iter().filter(|c| c["running"] == true).count(),
            1,
            "strictly one circle may run at a time"
        );
        assert_eq!(v["active_circle"], c2_id);

        // Pause active workspace -> neither Gateway nor any Circle runs, all stay saved.
        e.switch_connection("paused", None).await.unwrap();
        let paused_v = e.view(0.0);
        assert_eq!(paused_v["mode"], "paused");
        assert_eq!(paused_v["tray"], "paused");
        assert_eq!(paused_v["has_gateway"], true);
        assert_eq!(paused_v["circles"].as_array().unwrap().len(), 2);
        assert!(paused_v["circles"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["running"] == false));

        // Switch back to Circle 1 -> Circle 1 runs, Circle 2 stays stopped.
        e.switch_connection("circle", Some(c1_id.clone()))
            .await
            .unwrap();
        let v1 = e.view(0.0);
        assert_eq!(v1["mode"], "circle");
        assert_eq!(v1["active_circle"], c1_id);

        // Leave Circle 1 -> Circle 2 remains saved, Gateway remains saved.
        e.circle(json!({"op": "leave", "circle_id": c1_id}))
            .await
            .unwrap();
        let after_leave = e.view(0.0);
        assert_eq!(after_leave["circles"].as_array().unwrap().len(), 1);
        assert_eq!(after_leave["circles"][0]["id"], c2_id);
        assert_eq!(after_leave["has_gateway"], true);

        // Add a second saved Team Gateway profile and verify switching between gateways works and
        // leaving one preserves the other.
        let g2_id = config::new_gateway_id(&paths);
        assert_ne!(g2_id, "default");
        let g2_paths = config::gateway_paths(&paths, &g2_id).unwrap();
        let g2_key = protocol::DeviceKey::generate();
        let g2_device = Device {
            gateway: "https://work.example.com".into(),
            device_id: "dev_work".into(),
            person: "Alice".into(),
            roles: vec![protocol::messages::Role::Uses],
            own_donor: None,
        };
        config::write_json(&g2_paths.device(), &g2_device).unwrap();
        config::save_key(&g2_paths.key(), &g2_key).unwrap();
        assert_eq!(e.view(0.0)["gateways"].as_array().unwrap().len(), 2);

        e.switch_connection("gateway", Some(g2_id.clone()))
            .await
            .unwrap();
        let vg2 = e.view(0.0);
        assert_eq!(vg2["mode"], "gateway");
        assert_eq!(vg2["active_gateway"], g2_id);
        assert_eq!(vg2["device"]["gateway_host"], "work.example.com");

        e.leave_gateway(Some(&g2_id)).await.unwrap();
        let after_gw_leave = e.view(0.0);
        assert_eq!(after_gw_leave["gateways"].as_array().unwrap().len(), 1);
        assert_eq!(after_gw_leave["gateways"][0]["id"], "default");
        assert_eq!(after_gw_leave["circles"].as_array().unwrap().len(), 1);
        e.stop().await;
    }

    #[tokio::test]
    async fn corrupt_gateway_without_key_is_detected_and_recoverable() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let device = Device {
            gateway: "https://broken.example.com".into(),
            device_id: "dev_missing_key".into(),
            person: "Alice".into(),
            roles: vec![protocol::messages::Role::Uses],
            own_donor: None,
        };
        config::write_json(&paths.device(), &device).unwrap();
        // Deliberately omit device.key.
        assert_eq!(
            crate::circle::detect_mode(&paths),
            crate::circle::Mode::CorruptGateway
        );
        let e = Engine::new(paths.clone());
        let v = e.view(0.0);
        assert_eq!(v["mode"], "corrupt_gateway");
        assert_eq!(v["corrupt_gateway"], true);
        assert_eq!(v["ui_status"], "attention");

        e.leave_relay().await.unwrap();
        assert_eq!(
            crate::circle::detect_mode(&paths),
            crate::circle::Mode::None
        );
    }

    #[tokio::test]
    async fn circle_leave_clears_circle_and_returns_to_none_mode() {
        let _port = CIRCLE_PORT_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let e = Engine::new(paths.clone());
        let created = e
            .circle(json!({"op": "create", "name": "Friends"}))
            .await
            .unwrap();
        assert_eq!(created["name"], "Friends");
        assert_eq!(created["running"], true);
        assert!(e.app_file().circle_started);
        assert_eq!(e.view(0.0)["mode"], "circle");

        // Revision guard rejects stale expected_revision.
        let rev = created["revision"].as_u64().unwrap();
        let stale = e
            .circle(json!({
                "op": "limits",
                "providers": [],
                "limits": {"five_hours": 100, "week": 200, "slots": 1},
                "expected_revision": rev + 99
            }))
            .await;
        assert!(stale.is_err());

        // Pause works in Circle mode.
        e.set_paused(true).unwrap();
        assert!(e.paused());
        e.set_paused(false).unwrap();
        assert!(!e.paused());

        // Stop keeps saved Circle summary available offline and clears circle_started.
        let stopped = e.circle(json!({"op": "stop"})).await.unwrap();
        assert_eq!(stopped["stopped"], true);
        assert_eq!(stopped["name"], "Friends");
        assert!(!e.app_file().circle_started);

        // Leave removes circle.json and returns to unjoined `none` mode.
        let left = e.circle(json!({"op": "leave"})).await.unwrap();
        assert_eq!(left["left"], true);
        assert!(!paths.home.join("circle.json").exists());
        assert_eq!(e.view(0.0)["mode"], "none");
    }

    #[tokio::test]
    async fn offer_link_sets_dismissible_notice_when_already_connected() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let key = protocol::DeviceKey::generate();
        let device = Device {
            gateway: "https://relay.example.com".into(),
            device_id: "dev_1".into(),
            person: "Alice".into(),
            roles: vec![protocol::messages::Role::Uses],
            own_donor: None,
        };
        config::write_json(&paths.device(), &device).unwrap();
        config::save_key(&paths.key(), &key).unwrap();
        let e = Engine::new(paths);
        e.offer_link("relay://join/inv_new?gateway=https%3A%2F%2Fother.example".into())
            .await;
        assert!(e.view(0.0)["notice"]
            .as_str()
            .unwrap()
            .contains("Team Gateway"));
        e.clear_notice();
        assert!(e.view(0.0)["notice"].is_null());
    }

    #[tokio::test]
    async fn previewing_an_invitation_changes_nothing_and_a_new_circle_awaits_friends() {
        let _port = CIRCLE_PORT_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        // A login that is good for long, so that nothing is read or renewed anywhere.
        config::write_json(
            &paths.home.join(".credentials.json"),
            &json!({"claudeAiOauth":{"accessToken":"standin","expiresAt":4102444800000u64}}),
        )
        .unwrap();
        let e = Engine::new(paths.clone());
        e.circle(json!({"op":"create","name":"Friends","my_name":"Ada"}))
            .await
            .unwrap();
        let code = e.circle(json!({"op":"invite"})).await.unwrap()["code"].clone();
        let files = || {
            let mut all: Vec<_> = ["", "circle"]
                .iter()
                .flat_map(|d| std::fs::read_dir(paths.home.join(d)).unwrap())
                .map(|f| f.unwrap().path())
                .filter(|p| p.is_file())
                .map(|p| (p.clone(), std::fs::read(p).unwrap()))
                .collect();
            all.sort();
            all
        };
        let proxy = e.view(0.0)["proxy"].clone();
        assert_eq!(proxy["running"], true);
        let before = files();
        let v = e
            .circle(json!({"op":"invite_preview","code":code,"new":true}))
            .await
            .unwrap();
        assert_eq!(v["admin"]["label"], "Ada");
        assert_eq!(v["already_joined"], true);
        assert!(e
            .circle(json!({"op":"invite_preview","code":"circle1_bad"}))
            .await
            .is_err());
        assert!(files() == before, "a file changed");
        assert_eq!(e.view(0.0)["proxy"], proxy, "still running");

        // Sharing with nobody yet is not a limit that was reached.
        e.circle(json!({"op":"limits","providers":["claude"],
            "limits":{"five_hours":100000,"week":200000}}))
            .await
            .unwrap();
        for _ in 0..100 {
            if e.view(0.0)["ui_status"] == "awaiting_friends" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(e.view(0.0)["ui_status"], "awaiting_friends");
        e.stop().await;
    }

    #[test]
    fn a_damaged_settings_file_is_set_aside_and_edits_never_overwrite_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        std::fs::write(paths.home.join("app.json"), "{damaged").unwrap();
        update_app_file(&paths, |f| {
            f.circle_started = true;
            Ok(())
        })
        .unwrap();
        let aside: Vec<_> = std::fs::read_dir(&paths.home)
            .unwrap()
            .map(|f| f.unwrap().path())
            .filter(|p| p.to_string_lossy().contains("app.json.corrupt-"))
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(std::fs::read_to_string(&aside[0]).unwrap(), "{damaged");

        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..10 {
                        update_app_file(&paths, |f| {
                            f.active_circle.push('x');
                            Ok(())
                        })
                        .unwrap();
                    }
                });
            }
        });
        let f: AppFile = config::read_json(&paths.home.join("app.json")).unwrap();
        assert!(f.circle_started);
        assert_eq!(f.active_circle.len(), 40);
    }

    #[tokio::test]
    async fn detect_mode_reads_fresh_mode_after_in_place_app_json_edit() {
        let _port = CIRCLE_PORT_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let device = Device {
            gateway: "https://gw.example.com".into(),
            device_id: "dev_fresh_mode".into(),
            person: "Alice".into(),
            roles: vec![protocol::messages::Role::Uses],
            own_donor: None,
        };
        config::write_json(&paths.device(), &device).unwrap();
        config::save_key(&paths.key(), &protocol::DeviceKey::generate()).unwrap();
        let e = Engine::new(paths.clone());
        let _ = e
            .circle(json!({"op": "create", "name": "Studio"}))
            .await
            .unwrap();

        let app_path = paths.home.join("app.json");
        let old_time = std::time::SystemTime::now() - Duration::from_secs(60);
        let gw_json = r#"{"active_connection":"gateway"}"#;
        let circle_json = r#"{"active_connection": "circle"}"#;
        assert_eq!(gw_json.len(), circle_json.len());

        std::fs::write(&app_path, gw_json).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&app_path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        assert_eq!(
            crate::home::Home::read(&paths).mode,
            crate::circle::Mode::Gateway
        );

        // Equal-length in-place edit with restored mtime: detect_mode must still read fresh.
        {
            use std::io::{Seek, Write};
            let mut f = std::fs::File::options()
                .write(true)
                .open(&app_path)
                .unwrap();
            f.seek(std::io::SeekFrom::Start(0)).unwrap();
            f.write_all(circle_json.as_bytes()).unwrap();
            f.flush().unwrap();
            f.set_modified(old_time).unwrap();
        }
        assert_eq!(
            crate::circle::detect_mode(&paths),
            crate::circle::Mode::Circle
        );
        e.set_paused(true).unwrap();
        assert!(e.paused());
        assert!(crate::donor::read_owner(&paths.owner()).0.paused.is_empty());
        e.stop().await;
    }
}
