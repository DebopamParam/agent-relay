//! The app's work, in-process: joining, the first-run preview, and one [`Session`] of
//! relay-core (sharing and the local proxy) on the app's tokio runtime. The window and tray
//! only read [`Engine::view`] and call the methods here; nothing in this file knows about
//! Tauri.

use crate::config::{self, Device, Paths};
use crate::donor::{Donor, Logins};
use crate::link::{Fatal, Link};
use crate::logic::{self, Shares};
use crate::login_finder::{self, Candidate, Folder};
use crate::session::{Options, Session, StartError};
use crate::{account, join, launch, usage};
use policy::{Owner, Provider, Window};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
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
    /// Saved remote owner-control links for Gateway-direct grants that were not confirmed wiped
    /// before this computer left the gateway offline.
    #[serde(default)]
    pub pending_revocations: Vec<crate::hosted::PendingRevocation>,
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
            pending_revocations: Vec::new(),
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
    login_candidates: Mutex<Option<(Instant, Vec<Candidate>)>>,
    settings_change: tokio::sync::Mutex<()>,
    /// Something the tray should look at now.
    pub changed: Notify,
}

impl Engine {
    pub fn new(paths: Paths) -> Arc<Engine> {
        Arc::new(Engine {
            circle_service: Default::default(),
            paths,
            st: Mutex::new(St::default()),
            login_candidates: Mutex::new(None),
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

    fn save_app_file(&self, f: &AppFile) -> Result<(), String> {
        config::write_json(&self.paths.home.join("app.json"), f).map_err(|e| e.to_string())
    }

    pub fn log_path(&self) -> PathBuf {
        self.paths.logs().join("app.log")
    }

    fn joined(&self) -> Option<(Device, protocol::DeviceKey)> {
        config::load(&self.paths).ok()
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
        if let Some(raw) = env_override {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("off")
                || trimmed.eq_ignore_ascii_case("none")
            {
                return None;
            }
            if trimmed.eq_ignore_ascii_case("gateway") {
                return self.gateway();
            }
            if trimmed.eq_ignore_ascii_case("official") {
                return Some(DEFAULT_UPDATE_URL.trim_end_matches('/').to_string());
            }
            return clean_update_url(trimmed).ok();
        }
        let f = self.app_file();
        match f.update_source {
            UpdateSource::Official => Some(DEFAULT_UPDATE_URL.trim_end_matches('/').to_string()),
            UpdateSource::Gateway => self.gateway(),
            UpdateSource::Custom => clean_update_url(&f.update_url).ok(),
            UpdateSource::Off => None,
        }
    }

    /// Saves the person's chosen update source (`official`, `gateway`, `custom`, `off`).
    pub fn set_update_source(&self, source: &str, url: Option<String>) -> Result<(), String> {
        let parsed = UpdateSource::parse(source)
            .ok_or("Choose official, gateway, custom, or off for updates.")?;
        let mut f = self.app_file();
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
        self.save_app_file(&f)?;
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
        let mut f = self.app_file();
        if f.circle_started != on {
            f.circle_started = on;
            self.save_app_file(&f)?;
        }
        Ok(())
    }

    pub(crate) fn set_external_circle(&self, ext: Option<(u16, Value)>) {
        self.lock().external_circle = ext;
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
        let mut f = self.app_file();
        let before = f.pending_revocations.len();
        f.pending_revocations.retain(|r| r.id != id);
        if f.pending_revocations.len() == before {
            return Err("That pending revocation record was not found.".into());
        }
        self.save_app_file(&f)?;
        self.changed.notify_one();
        Ok(())
    }

    /// Resolves an ambiguous home containing both `device.json` and `circle.json` by keeping one
    /// mode and cleanly removing the other (never touching local provider logins).
    pub async fn resolve_conflict(self: &Arc<Self>, keep: &str) -> Result<(), String> {
        match keep {
            "gateway" => {
                {
                    let mut service = self.circle_service.lock().await;
                    service.take();
                }
                crate::circle::leave(&self.paths).await?;
                self.set_circle_started(false)?;
                self.set_external_circle(None);
                self.boot().await;
                self.changed.notify_one();
                Ok(())
            }
            "circle" => {
                self.leave_relay().await?;
                self.changed.notify_one();
                Ok(())
            }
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
            crate::circle::Mode::Conflict | crate::circle::Mode::CorruptCircle => return,
            crate::circle::Mode::Circle => {
                if let Some(ext) = crate::circle::probe_external(&self.paths).await {
                    self.set_external_circle(Some(ext));
                    self.changed.notify_one();
                    return;
                }
                if self.app_file().circle_started {
                    match self.circle(json!({"op": "start"})).await {
                        Ok(_) => self.lock().circle_boot_error = None,
                        Err(e) => self.lock().circle_boot_error = Some(e),
                    }
                    self.changed.notify_one();
                }
                return;
            }
            crate::circle::Mode::None => return,
            crate::circle::Mode::Gateway => {}
        }
        if self.joined().is_none() {
            return;
        }
        if self.app_file().started {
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
                "This computer already joined a relay, so the new invite was not used. Open Connections to switch."
                    .into(),
            );
            self.changed.notify_one();
            return;
        }
        if crate::circle::configured(&self.paths) {
            self.lock().notice = Some(
                "This computer is configured for a Private Circle, so the gateway invite was not used. Open Connections to switch."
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
        if crate::circle::configured(&self.paths) {
            return Err(
                "Leave your Private Circle in Connections first before joining a gateway.".into(),
            );
        }
        let my_gen = {
            let mut st = self.lock();
            if st.joining {
                return Err("Already joining.".into());
            }
            if self.joined().is_some() {
                return Err("This computer already joined a relay.".into());
            }
            st.joining = true;
            st.join_gen = st.join_gen.saturating_add(1);
            st.join_error = None;
            st.join_gen
        };
        let paths = self.paths.clone();
        let link_for_task = link.clone();
        let name_for_task = name.clone();
        let handle =
            tokio::spawn(async move { join::join(&paths, &link_for_task, &name_for_task).await });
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
                if device.uses() {
                    let _ = launch::ensure_profiles(&self.paths, config::DEFAULT_MODEL);
                }
                let mut f = self.app_file();
                f.name = name.clone();
                f.started = false;
                let _ = self.save_app_file(&f);
                crate::say(&format!(
                    "joined {} as {} (device {})",
                    device.gateway, name, device.device_id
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
        let data: Value = config::read_json(&self.paths.owner()).unwrap_or(Value::Null);
        policy::clean_owner(&data)
    }

    /// Saves the owner's settings: through the donor when sharing (the gateway hears at once),
    /// else into `owner.json` for the session to read when it starts.
    fn save_owner(&self, owner: &Owner) -> Result<(), String> {
        if let Some(d) = self.lock().session.as_ref().and_then(|s| s.donor.clone()) {
            d.set_owner(&owner.to_json());
            return Ok(());
        }
        let old: Value = config::read_json(&self.paths.owner()).unwrap_or(Value::Null);
        let mut saved = owner.to_json();
        if let Some(k) = old.get("key") {
            saved["key"] = k.clone();
        }
        config::write_json(&self.paths.owner(), &saved).map_err(|e| e.to_string())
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
        let mut f = self.app_file();
        f.started = true;
        f.keep_fresh = keep_fresh;
        self.save_app_file(&f)?;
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
        let candidates = self.candidates(&f);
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
        let mut circle = self.circle_service.lock().await;
        circle.take();
    }

    /// Leaves the currently joined gateway: attempts to revoke any active Gateway-direct grants
    /// while connected, saves a remote owner-control recovery record for any grant not confirmed
    /// wiped, stops the session, clears `device.json` / device key / `owner.json`, and resets
    /// gateway state in `app.json` so the app returns cleanly to the Connections screen. Local
    /// provider logins are never touched.
    pub async fn leave_relay(&self) -> Result<(), String> {
        let _change = self.settings_change.lock().await;
        let mut f = self.app_file();
        let joined = self.joined();
        let mut confirmed_revoked = std::collections::BTreeSet::new();
        let mut remote_until: std::collections::BTreeMap<String, u64> = Default::default();
        if !f.hosted.is_empty() {
            let link = self.lock().session.as_ref().map(|s| s.link.clone());
            if let Some(link) = link {
                let ids: Vec<String> = f.hosted.keys().cloned().collect();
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
                        || ids
                            .iter()
                            .all(|id| link.hosted.state(id).is_some_and(|s| s.state == "revoked"))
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
            if let Some((device, key)) = &joined {
                for (id, consent) in &f.hosted {
                    if confirmed_revoked.contains(id) {
                        continue;
                    }
                    if let Some(rec) =
                        consent.pending_revocation(id, device, key, remote_until.get(id).copied())
                    {
                        f.pending_revocations.retain(|r| r.id != rec.id);
                        f.pending_revocations.push(rec);
                    }
                }
            }
        }
        // Only stop the gateway session/preview; never touch a separate circle service if resolving
        // a conflict.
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
        config::clear_device(&self.paths)?;
        f.started = false;
        f.hosted.clear();
        f.name.clear();
        f.disabled_defaults.clear();
        f.shared_folders.clear();
        self.save_app_file(&f)?;
        let ext = self.lock().external_circle.clone();
        let mut st = self.lock();
        *st = St::default();
        st.external_circle = ext;
        drop(st);
        crate::say("■ left relay");
        self.changed.notify_one();
        Ok(())
    }

    /// The agents this device shares (from the invite).
    fn shared_agents(&self) -> Vec<Provider> {
        let admin = self.admin();
        if admin.is_empty() {
            return Provider::ALL.to_vec();
        }
        admin.keys().copied().collect()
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
        if crate::circle::detect_mode(&self.paths) == crate::circle::Mode::Circle {
            if let Ok(guard) = self.circle_service.try_lock() {
                if let Some(svc) = guard.as_ref() {
                    return svc.paused();
                }
            }
            if let Some((_, v)) = &self.lock().external_circle {
                return v["paused"].as_bool().unwrap_or(false);
            }
            return crate::circle::summary(&self.paths)
                .and_then(|v| v["paused"].as_bool())
                .unwrap_or(false);
        }
        let owner = self.owner();
        let agents = self.shared_agents();
        !agents.is_empty() && agents.iter().all(|p| owner.paused.contains(p))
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

    fn candidates(&self, f: &AppFile) -> Vec<Candidate> {
        let mut cache = self
            .login_candidates
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, candidates)) = cache.as_ref() {
            if at.elapsed() < Duration::from_secs(15) {
                return candidates.clone();
            }
        }
        let folders: Vec<_> = f
            .shared_folders
            .iter()
            .chain(&f.added_folders)
            .cloned()
            .collect();
        let found = login_finder::discover(&folders);
        *cache = Some((Instant::now(), found.clone()));
        found
    }

    pub async fn add_login(&self, provider: &str, path: &str) -> Result<String, String> {
        let _change = self.settings_change.lock().await;
        let provider = Provider::parse(provider).ok_or("Unknown agent.")?;
        let folder = Folder::manual(provider, path).ok_or("Enter an absolute folder path.")?;
        if !Logins::for_folder(&folder, cfg!(target_os = "macos")).has_marker(provider) {
            return Err("No login marker was found in that folder.".into());
        }
        let mut f = self.app_file();
        if f.added_folders.contains(&folder) {
            return Ok("This folder is already listed.".into());
        }
        let mut all: Vec<_> = f
            .shared_folders
            .iter()
            .chain(&f.added_folders)
            .cloned()
            .collect();
        all.push(folder.clone());
        let found = login_finder::discover(&all);
        if !found.iter().any(|c| c.folder == folder && !c.primary) {
            return Ok("This account is already listed.".into());
        }
        f.added_folders.push(folder);
        self.save_app_file(&f)?;
        *self
            .login_candidates
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), found));
        Ok("Folder added.".into())
    }

    pub fn owner_link(&self, id: &str) -> Result<String, String> {
        let (device, key) = self.joined().ok_or("No joined device.")?;
        self.app_file()
            .hosted
            .get(id)
            .and_then(|c| c.owner_link(&device, &key))
            .ok_or("No hosted login.".into())
    }

    pub async fn set_hosted(self: &Arc<Self>, id: &str, enabled: bool) -> Result<(), String> {
        let _change = self.settings_change.lock().await;
        let mut f = self.app_file();
        let link = self
            .lock()
            .session
            .as_ref()
            .map(|s| s.link.clone())
            .ok_or("Start sharing first.")?;
        if enabled {
            if f.hosted.contains_key(id) {
                return Err("Stop the previous grant first.".into());
            }
            let candidate = self
                .candidates(&f)
                .into_iter()
                .find(|c| c.id() == id)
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
            f.hosted.insert(
                id.into(),
                crate::hosted::Consent::new(&link.device, donor, p, account, &access)?,
            );
        } else {
            let Some(c) = f.hosted.get_mut(id) else {
                return Ok(());
            };
            c.pending = true;
            link.hosted.stop(id);
            self.save_app_file(&f)?;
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
            let c = f.hosted.remove(id).expect("marked pending");
            if c.account.is_none() {
                f.disabled_defaults.push(c.provider);
            } else {
                f.shared_folders.retain(|folder| folder.key() != id);
            }
        }
        self.save_app_file(&f)?;
        self.restart_if_started(f.started).await
    }

    pub async fn set_login(self: &Arc<Self>, id: &str, enabled: bool) -> Result<(), String> {
        if self.app_file().hosted.contains_key(id) {
            if enabled {
                return Err("Stop the hosted grant before switching modes.".into());
            }
            return self.set_hosted(id, false).await;
        }
        let _change = self.settings_change.lock().await;
        let mut f = self.app_file();
        let candidate = self
            .candidates(&f)
            .into_iter()
            .find(|c| c.id() == id)
            .ok_or("That login folder is no longer listed.")?;
        let p = candidate.folder.provider;
        if enabled && !self.admin().contains_key(&p) {
            return Err("The admin has not enabled sharing for this agent.".into());
        }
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
        self.save_app_file(&f)?;
        self.restart_if_started(f.started).await
    }

    pub async fn set_login_share(&self, id: &str, window: &str, value: f64) -> Result<(), String> {
        let _change = self.settings_change.lock().await;
        let candidate = self
            .candidates(&self.app_file())
            .into_iter()
            .find(|c| c.id() == id)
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
        let owner = donor.as_ref().map_or_else(
            || {
                let data = config::read_json(&path).unwrap_or(Value::Null);
                policy::clean_owner(&data)
            },
            |d| d.owner(),
        );
        let owner = logic::set_share(&owner, &self.admin(), p, w, value)
            .ok_or("Choose a share within the admin's limit for that agent and window.")?;
        self.hosted_share(id, w, value)?;
        if let Some(donor) = donor {
            donor.set_owner(&owner.to_json());
            Ok(())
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
        let mut f = self.app_file();
        if f.keep_fresh == on {
            return Ok(());
        }
        f.keep_fresh = on;
        self.save_app_file(&f)?;
        if crate::circle::detect_mode(&self.paths) == crate::circle::Mode::Circle {
            let mut svc = self.circle_service.lock().await;
            if svc.take().is_some() {
                drop(svc);
                let _ = self.circle(json!({"op": "start"})).await?;
            }
            return Ok(());
        }
        self.restart_if_started(f.started).await
    }

    fn circle_live_snapshot(&self) -> Option<Value> {
        if let Ok(guard) = self.circle_service.try_lock() {
            if let Some(svc) = guard.as_ref() {
                return Some(svc.snapshot());
            }
        }
        self.lock().external_circle.as_ref().map(|(_, v)| v.clone())
    }

    /// The inputs of the tray state.
    pub fn status(&self) -> logic::Status {
        let mode = crate::circle::detect_mode(&self.paths);
        match mode {
            crate::circle::Mode::Conflict | crate::circle::Mode::CorruptCircle => {
                return logic::Status {
                    running: false,
                    fatal: true,
                    ..logic::Status::default()
                };
            }
            crate::circle::Mode::Circle => {
                if let Some(snap) = self.circle_live_snapshot() {
                    let shares = snap["providers"].as_array().is_some_and(|a| !a.is_empty());
                    let paused = snap["paused"].as_bool().unwrap_or(false);
                    return logic::Status {
                        running: true,
                        shares,
                        paused_by_owner: shares && paused,
                        ..logic::Status::default()
                    };
                }
                return logic::Status {
                    running: false,
                    ..logic::Status::default()
                };
            }
            crate::circle::Mode::None => {
                return logic::Status::default();
            }
            crate::circle::Mode::Gateway => {}
        }
        let joined = self.joined();
        let f = self.app_file();
        let st = self.lock();
        let session = st.session.as_ref();
        let link = session.map(|s| s.link.clone());
        let donor = session.and_then(|s| s.donor.clone());
        let start_error = st.start_error.is_some();
        drop(st);
        let view = donor
            .as_ref()
            .map(|d| d.page_state())
            .unwrap_or(Value::Null);
        let owner = self.owner();
        let agents = self.shared_agents();
        logic::Status {
            running: joined.is_some() && f.started && link.is_some() && !start_error,
            fatal: link.as_ref().is_some_and(|l| l.fatal().is_some()),
            offline_for: link.as_ref().map_or(Duration::ZERO, |l| l.offline_for()),
            renew_failed: view["renew_failed"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
                || link.as_ref().is_some_and(|l| {
                    l.accounts.values().any(|d| {
                        d.page_state()["renew_failed"]
                            .as_array()
                            .is_some_and(|a| !a.is_empty())
                    })
                }),
            shares: joined.as_ref().is_some_and(|(d, _)| d.shares()),
            paused_by_owner: !agents.is_empty() && agents.iter().all(|p| owner.paused.contains(p)),
            paused_by_admin: view["view"]["paused_by"] == "admin"
                && link.as_ref().is_none_or(|l| {
                    l.accounts
                        .values()
                        .all(|d| d.page_state()["view"]["paused_by"] == "admin")
                }),
        }
    }

    /// The tray's first menu line.
    pub fn headline(&self) -> String {
        let mode = crate::circle::detect_mode(&self.paths);
        match mode {
            crate::circle::Mode::Conflict => {
                return "Both gateway and circle files exist · choose one".into();
            }
            crate::circle::Mode::CorruptCircle => {
                return "Saved circle state is unreadable · reset in Connections".into();
            }
            crate::circle::Mode::Circle => {
                if let Some(snap) = self.circle_live_snapshot() {
                    let name = snap["name"].as_str().unwrap_or("Private circle");
                    let shares = snap["providers"].as_array().is_some_and(|a| !a.is_empty());
                    let paused = snap["paused"].as_bool().unwrap_or(false);
                    let ready_logins = snap["ready_logins"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty());
                    let ext = snap["external"].as_bool().unwrap_or(false);
                    let suffix = if ext { " (CLI)" } else { "" };
                    if shares && paused {
                        return format!("{name} · Paused{suffix}");
                    }
                    if shares && !ready_logins {
                        return format!("{name} · No logins ready{suffix}");
                    }
                    if shares {
                        return format!("{name} · Sharing{suffix}");
                    }
                    return format!("{name} · Ready{suffix}");
                }
                let name = crate::circle::summary(&self.paths)
                    .and_then(|s| s["name"].as_str().map(String::from))
                    .unwrap_or_else(|| "Private circle".into());
                return format!("{name} · Stopped");
            }
            crate::circle::Mode::None => {
                return "Choose a Gateway or Private Circle to get started".into();
            }
            crate::circle::Mode::Gateway => {}
        }
        let status = self.status();
        let connected = self
            .lock()
            .session
            .as_ref()
            .is_some_and(|s| s.link.connected());
        let gateway = self
            .joined()
            .map(|(d, _)| host_of(&d.gateway))
            .unwrap_or_default();
        let name = {
            let saved = self.app_file().name;
            if !saved.is_empty() {
                saved
            } else {
                self.joined().map(|(d, _)| d.person).unwrap_or_default()
            }
        };
        let suffix = if name.is_empty() {
            String::new()
        } else {
            format!(" · {name}")
        };
        match logic::tray_state(&status) {
            logic::Tray::Offline => format!("Can't reach {gateway} · retrying"),
            logic::Tray::Paused if status.paused_by_admin => "Paused by the admin".into(),
            logic::Tray::Paused => "Paused by you".into(),
            logic::Tray::Attention if !status.running => {
                if self.joined().is_none() {
                    "Choose a Gateway or Private Circle to get started".into()
                } else {
                    "Press Start to finish setting up".into()
                }
            }
            logic::Tray::Attention if status.fatal => self.fatal_message(),
            logic::Tray::Attention => "A login could not be renewed · sign in again".into(),
            logic::Tray::Sharing if !connected => format!("Connecting to {gateway}…"),
            logic::Tray::Sharing if status.shares => {
                let f = self.app_file();
                let any_ready = self.candidates(&f).iter().any(|c| {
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
        let mode = crate::circle::detect_mode(&self.paths);
        let joined = self.joined();
        let f = self.app_file();
        let status = self.status();
        let tray = logic::tray_state(&status);
        let circle_live = self.circle_live_snapshot();
        let circle_summary = circle_live
            .clone()
            .or_else(|| crate::circle::summary(&self.paths));
        let st = self.lock();
        let phase = match (&joined, f.started) {
            (None, _) => "join",
            (Some(_), false) => "welcome",
            (Some(_), true) => "main",
        };
        let hint_gateway = st
            .hint
            .as_deref()
            .and_then(|l| join::parse_link(l).ok())
            .map(|(g, _)| g);
        let link = st
            .session
            .as_ref()
            .map(|s| s.link.clone())
            .or(st.preview.clone());
        let donor = st.session.as_ref().and_then(|s| s.donor.clone());
        let served = st.session.as_ref().and_then(|s| s.served.clone());
        let circle_boot_error = st.circle_boot_error.clone();
        let base = json!({
            "version": config::version(),
            "phase": phase,
            "mode": mode.as_str(),
            "circle_configured": crate::circle::configured(&self.paths),
            "circle_started": f.circle_started,
            "circle_summary": circle_summary,
            "circle_boot_error": circle_boot_error,
            "tray": tray.as_str(),
            "joining": st.joining,
            "hint_gateway": hint_gateway,
            "join_error": st.join_error,
            "notice": st.notice,
            "starting": st.starting,
            "start_error": st.start_error,
            "proxy_error": st.proxy_error,
            "host_name": config::host_name(),
            "misplaced": misplaced(),
        });
        drop(st);
        let mut v = base;
        let now_s = config::now() as u64;
        let update_target = self.update_target();
        let update_overridden = std::env::var_os("RELAY_UPDATE_URL").is_some();
        v["headline"] = json!(self.headline());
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
        // visibility into local logins, CLI installation, and the account skill.
        v["skill"] = json!(crate::skill::dir(&self.paths).join("SKILL.md"));
        v["cli"] = cli_state();
        let candidates = self.candidates(&f);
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
        if mode == crate::circle::Mode::Circle {
            let circle_running = circle_live.is_some();
            let circle_port = circle_live
                .as_ref()
                .and_then(|s| s["port"].as_u64())
                .map(|p| p as u16)
                .unwrap_or_else(|| account::proxy_port(&self.paths, None));
            let circle_url = format!("http://127.0.0.1:{circle_port}");
            v["proxy"] = json!({"url": circle_url, "running": circle_running});
            let local: Option<config::Local> = config::read_json(&self.paths.local());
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
            let shares = circle_live
                .as_ref()
                .and_then(|s| s["providers"].as_array())
                .is_some_and(|a| !a.is_empty());
            let paused = circle_live
                .as_ref()
                .and_then(|s| s["paused"].as_bool())
                .unwrap_or(false);
            let ready_logins = circle_live
                .as_ref()
                .and_then(|s| s["ready_logins"].as_array())
                .is_some_and(|a| !a.is_empty());
            v["ui_status"] = json!(if !circle_running {
                "stopped"
            } else if shares && paused {
                "paused"
            } else if shares && !ready_logins {
                "connected_no_logins"
            } else if shares {
                "sharing"
            } else {
                "ready"
            });
            return v;
        }
        if mode == crate::circle::Mode::Conflict || mode == crate::circle::Mode::CorruptCircle {
            v["ui_status"] = json!("attention");
            if let Some((device, _)) = &joined {
                v["device"] = json!({
                    "gateway": device.gateway,
                    "gateway_host": host_of(&device.gateway),
                    "device_id": device.device_id,
                    "person": device.person,
                    "name": if f.name.is_empty() { config::host_name() } else { f.name.clone() },
                    "shares": device.shares(),
                    "uses": device.uses(),
                });
            }
            return v;
        }
        let Some((device, _)) = joined else {
            v["ui_status"] = json!("setup");
            return v;
        };
        let welcome = link.as_ref().and_then(|l| l.welcome());
        let admin = self.admin();
        let owner = self.owner();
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
                let state = active.map(|d| d.page_state()).unwrap_or(Value::Null);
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
                    "direct":f.hosted.contains_key(&id), "hosted":hosted, "wipe_pending":f.hosted.get(&id).is_some_and(|c|c.pending),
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
        let store = usage::load(&self.paths);
        let page = donor
            .as_ref()
            .map(|d| d.page_state())
            .unwrap_or(Value::Null);
        let last_served = page["history"]
            .as_array()
            .and_then(|h| h.first())
            .map(|e| e["at"].clone());
        v["device"] = json!({
            "gateway": device.gateway, "gateway_host": host_of(&device.gateway),
            "device_id": device.device_id,
            "person": welcome.as_ref().map(|w| w.person.clone()).unwrap_or(device.person.clone()),
            "name": if f.name.is_empty() { config::host_name() } else { f.name.clone() },
            "shares": device.shares(), "uses": device.uses(),
        });
        let connected = link.as_ref().is_some_and(|l| l.connected());
        let any_ready_login = login_list.iter().any(|l| {
            l["found"].as_bool().unwrap_or(false) && l["enabled"].as_bool().unwrap_or(false)
        });
        let unresolved_hosted = f.hosted.keys().any(|id| {
            !link
                .as_ref()
                .and_then(|l| l.hosted.state(id))
                .is_some_and(|s| s.state == "revoked")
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
        v["proxy"] = match &served {
            Some(s) => json!({"url": s.url, "running": true}),
            None => {
                json!({"url": format!("http://127.0.0.1:{}", config::SERVE_PORT), "running": false})
            }
        };
        // The relay account for other apps, as `relay account` gives it: from this app's
        // proxy, or the key and port another proxy of this home (`relay serve`) recorded.
        let local: Option<config::Local> = config::read_json(&self.paths.local());
        let proxy = served
            .as_ref()
            .map(|s| (s.url.clone(), s.key.clone()))
            .or_else(|| {
                let l = local.filter(|l| l.local_key.starts_with("relay-local-"))?;
                let port = account::proxy_port(&self.paths, None);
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
        // The skill the person's coding agent reads, kept current by boot().
        v["skill"] = json!(crate::skill::dir(&self.paths).join("SKILL.md"));
        v["cli"] = cli_state();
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
        let device = self.joined().map(|(d, _)| d);
        let info = format!(
            "Agent Relay {}\nos {}\ngateway {}\ndevice {}\n",
            config::version(),
            config::os(),
            device.as_ref().map_or("-", |d| d.gateway.as_str()),
            device.as_ref().map_or("-", |d| d.device_id.as_str()),
        );
        let zip = crate::zip::store(&[("app.log", &log), ("info.txt", info.as_bytes())]);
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
        _ => crate::windows::on_user_path(dir),
    };
    *seen = Some((Instant::now(), on));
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
        let mut f = self.app_file();
        if !f.relay_command {
            f.relay_command = true;
            self.save_app_file(&f)?;
        }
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

    #[tokio::test]
    async fn conflict_detection_and_resolution_keep_chosen_mode() {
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
        config::write_json(&paths.home.join("circle.json"), &json!({"broken": true})).unwrap();

        assert_eq!(
            crate::circle::detect_mode(&paths),
            crate::circle::Mode::Conflict
        );
        assert!(crate::circle::device(&paths).is_err());

        let e = Engine::new(paths.clone());
        let v = e.view(0.0);
        assert_eq!(v["mode"], "conflict");
        assert_eq!(v["ui_status"], "attention");

        e.resolve_conflict("gateway").await.unwrap();
        assert_eq!(
            crate::circle::detect_mode(&paths),
            crate::circle::Mode::Gateway
        );
        assert!(!paths.home.join("circle.json").exists());
        assert!(paths.device().exists());
    }

    #[tokio::test]
    async fn circle_leave_clears_circle_and_returns_to_none_mode() {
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
            .contains("Connections"));
        e.clear_notice();
        assert!(e.view(0.0)["notice"].is_null());
    }
}
