//! Where the app keeps its files, and the device it joined as.
//!
//! The app home is `$RELAY_APP_HOME`, else on macOS `~/Library/Application Support/Agent
//! Relay`, on Windows `%APPDATA%\Agent Relay`, else `$XDG_CONFIG_HOME/agent-relay`, else
//! `~/.config/agent-relay`. It holds:
//!
//! - `device.json`: the gateway, device id, person and roles (no secret);
//! - `device.key`: the Ed25519 device key, base64, mode 600. On macOS the key is kept in the
//!   login keychain instead (item "Agent Relay device key", account: the app home), and this
//!   file only when the keychain refuses ([`device_key`], [`store_device_key`]). On Windows
//!   it is this file, with an access list for the person alone ([`crate::windows`]);
//! - `local.json`: the local proxy key of `relay serve`, mode 600;
//! - `owner.json`: the owner's pauses and limits and the owner page key, mode 600;
//! - `usage.json`: this device's own requests through the pool (counts, no content);
//! - `codex/`, `claude/`, `codex-serve/`: the relay profiles the agents run with. The
//!   person's own `~/.codex` and `~/.claude` are never read or written for use of the pool.

use crate::stamp::Cache;
use protocol::messages::Role;
use protocol::DeviceKey;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The local proxy port of `relay serve`, as `consumer.py serve`.
pub const SERVE_PORT: u16 = 47800;
/// The owner page port, as donor.py.
pub const PANEL_PORT: u16 = 47900;
/// The env var Codex reads the relay key from (the local key, never a real secret).
pub const TOKEN_ENV: &str = "AGENT_RELAY_KEY";
pub const DEFAULT_MODEL: &str = "gpt-6.1-sol";

/// The app version sent in `hello` and `status`. `RELAY_APP_VERSION` overrides it for tests.
pub fn version() -> String {
    std::env::var("RELAY_APP_VERSION")
        .ok()
        .filter(|v| protocol::Version::parse(v).is_some())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

pub fn os() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The person's home folder: `$HOME`; on Windows `%USERPROFILE%` (as Claude Code, Codex and
/// Node find it), else `$HOME`.
pub fn home_dir() -> PathBuf {
    let var = |v: &str| std::env::var_os(v).filter(|h| !h.is_empty());
    let found = if cfg!(windows) {
        var("USERPROFILE").or_else(|| var("HOME"))
    } else {
        var("HOME")
    };
    found
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The files of one app home.
#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
}

/// The app home when `RELAY_APP_HOME` is not set.
pub fn default_home() -> PathBuf {
    if cfg!(target_os = "macos") {
        let home = home_dir().join("Library/Application Support/Agent Relay");
        // A `relay` set up before the app moved its files keeps its old home.
        let old = home_dir().join(".config").join("agent-relay");
        if !home.join("device.json").exists() && old.join("device.json").exists() {
            return old;
        }
        return home;
    }
    if cfg!(windows) {
        // Roaming application data, as other apps keep their settings; the person's own.
        let appdata = std::env::var_os("APPDATA")
            .filter(|a| !a.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
        return appdata.join("Agent Relay");
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty()) {
        return PathBuf::from(x).join("agent-relay");
    }
    home_dir().join(".config").join("agent-relay")
}

impl Paths {
    pub fn from_env() -> Paths {
        let home = match std::env::var_os("RELAY_APP_HOME").filter(|h| !h.is_empty()) {
            Some(h) => PathBuf::from(h),
            None => default_home(),
        };
        // Windows: the home's access list for the person alone, once per process, so what
        // is written in it later inherits that (private_write then needs no tool per file).
        #[cfg(windows)]
        if home.is_dir() && !crate::windows::is_private(&home) {
            let _ = crate::windows::restrict(&home, true);
        }
        Paths { home }
    }

    /// Where the logs go: `~/Library/Logs/Agent Relay` on macOS for the default home, else
    /// `logs/` in the app home.
    pub fn logs(&self) -> PathBuf {
        if cfg!(target_os = "macos") && std::env::var_os("RELAY_APP_HOME").is_none() {
            return home_dir().join("Library/Logs/Agent Relay");
        }
        self.home.join("logs")
    }

    /// The `relay` command's own log: in [`Paths::logs`] on macOS, else `relay.log` in the home.
    pub fn relay_log(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            return self.logs().join("relay.log");
        }
        self.home.join("relay.log")
    }

    pub fn device(&self) -> PathBuf {
        self.home.join("device.json")
    }
    pub fn key(&self) -> PathBuf {
        self.home.join("device.key")
    }
    pub fn local(&self) -> PathBuf {
        self.home.join("local.json")
    }
    pub fn owner(&self) -> PathBuf {
        self.home.join("owner.json")
    }
    pub fn usage(&self) -> PathBuf {
        self.home.join("usage.json")
    }
    pub fn codex(&self) -> PathBuf {
        self.home.join("codex")
    }
    pub fn claude(&self) -> PathBuf {
        self.home.join("claude")
    }
    pub fn codex_serve(&self) -> PathBuf {
        self.home.join("codex-serve")
    }
}

/// `device.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Device {
    pub gateway: String,
    pub device_id: String,
    pub person: String,
    pub roles: Vec<Role>,
    #[serde(default)]
    pub own_donor: Option<String>,
}

impl Device {
    pub fn shares(&self) -> bool {
        self.roles.contains(&Role::Shares)
    }
    pub fn uses(&self) -> bool {
        self.roles.contains(&Role::Uses)
    }
}

/// Creates the directory (mode 700) and writes the file through a temporary one with mode
/// 600, so a reader never sees half a file and nobody else can read it. On Windows the file
/// gets an access list for the person alone, unless its folder has one already.
///
/// The temporary name is random, so two writers never share one, and a failed write leaves
/// the old file and no temporary behind. On Unix the folder is synced too, so the rename
/// survives a power cut.
pub fn private_write(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        make_dir(dir)?;
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
        .to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", protocol::token_hex(8)));
    let written = (|| {
        let mut f = open_private(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
        return written;
    }
    // The new content is already in place. A filesystem that cannot sync a folder is no
    // reason to report the write as failed.
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

#[cfg(unix)]
fn open_private(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    // The umask can only have narrowed the mode; make it exact.
    use std::os::unix::fs::PermissionsExt as _;
    f.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(f)
}

#[cfg(windows)]
fn open_private(path: &Path) -> io::Result<fs::File> {
    let f = fs::File::create(path)?;
    if !path.parent().is_some_and(crate::windows::is_private) {
        crate::windows::restrict(path, false)?;
    }
    Ok(f)
}

#[cfg(not(any(unix, windows)))]
fn open_private(path: &Path) -> io::Result<fs::File> {
    fs::File::create(path)
}

/// Creates the directory and any missing parents, mode 700. On Windows the topmost folder it
/// makes gets an access list for the person alone, which the rest inherit.
pub fn make_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(windows)]
    {
        let mut top = None;
        let mut d = Some(dir);
        while let Some(p) = d.filter(|p| !p.as_os_str().is_empty() && !p.exists()) {
            top = Some(p.to_path_buf());
            d = p.parent();
        }
        fs::create_dir_all(dir)?;
        match top {
            Some(top) => crate::windows::restrict(&top, true),
            None => Ok(()),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs::create_dir_all(dir)
    }
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let text = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    private_write(path, &text)
}

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Why a state file could not be used. A missing file is not an error: see [`read_state`].
#[derive(Debug)]
pub enum BadFile {
    /// The file is there and could not be read (permissions, too many open files, ...).
    Io(io::Error),
    /// The file was read and is not what this app writes.
    Corrupt,
}

impl std::fmt::Display for BadFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BadFile::Io(e) => write!(f, "cannot be read ({})", e.kind()),
            BadFile::Corrupt => f.write_str("is damaged"),
        }
    }
}

/// Reads a state file, keeping "not there" apart from "there but unusable", so nothing falls
/// back to defaults over state that exists.
pub fn read_state<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, BadFile> {
    match fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|_| BadFile::Corrupt),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(BadFile::Io(e)),
    }
}

/// Moves a damaged file aside as `<name>.corrupt-<unix time>`, in the same folder with the
/// same access, so its content is kept for a person to look at.
pub fn quarantine(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
        .to_string_lossy();
    let at = now() as u64;
    let mut to = path.with_file_name(format!("{name}.corrupt-{at}"));
    if to.exists() {
        to = path.with_file_name(format!("{name}.corrupt-{at}-{}", protocol::token_hex(3)));
    }
    fs::rename(path, &to)?;
    crate::say(&format!(
        "! {name} was damaged and has been moved to {}",
        to.file_name().unwrap_or_default().to_string_lossy()
    ));
    Ok(to)
}

/// Opens (and makes) a lock file. The lock is the operating system's, so it ends with the
/// process that holds it, whatever is left on disk.
pub fn lock_file(path: &Path) -> io::Result<fs::File> {
    if let Some(dir) = path.parent() {
        make_dir(dir)?;
    }
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

/// The right to share this app home's logins: `<home>/active.lock`, held for as long as a
/// pool runs. A circle holds it alone. Several processes sharing with one gateway hold it
/// together, since the gateway itself keeps one of them. So no login is ever in two pools.
#[derive(Debug)]
pub struct ActivePool {
    _file: fs::File,
}

impl ActivePool {
    const BUSY: &'static str = "Another pool on this computer is still using these logins. Stop it first (`relay circle stop`, or close the other Agent Relay process) and try again.";

    /// `holder` names the pool, as `circle:<id>` or `gateway:<id>`.
    fn take(base: &Paths, holder: &str, alone: bool) -> Result<Self, String> {
        use std::io::{Read as _, Seek as _};
        let path = base.home.join("active.lock");
        let mut file =
            lock_file(&path).map_err(|e| format!("Cannot open active.lock: {}", e.kind()))?;
        let first = file.try_lock().is_ok();
        if first {
            let write = |f: &mut fs::File| -> io::Result<()> {
                f.set_len(0)?;
                f.rewind()?;
                f.write_all(holder.as_bytes())?;
                f.flush()
            };
            write(&mut file).map_err(|e| format!("Cannot write active.lock: {}", e.kind()))?;
            if alone {
                return Ok(Self { _file: file });
            }
            file.unlock()
                .map_err(|e| format!("Cannot use active.lock: {}", e.kind()))?;
        }
        if alone || file.try_lock_shared().is_err() {
            return Err(Self::BUSY.into());
        }
        // Whoever wrote the name last holds the lock with us, or lost it to us.
        let mut name = String::new();
        file.rewind()
            .and_then(|_| file.read_to_string(&mut name))
            .map_err(|_| Self::BUSY.to_string())?;
        if name != holder {
            return Err(Self::BUSY.into());
        }
        Ok(Self { _file: file })
    }

    pub fn circle(base: &Paths, id: &str) -> Result<Self, String> {
        Self::take(base, &format!("circle:{id}"), true)
    }

    pub fn gateway(base: &Paths, id: &str) -> Result<Self, String> {
        Self::take(base, &format!("gateway:{id}"), false)
    }
}

/// The joined device and its key, or a message saying how to join.
pub fn load(paths: &Paths) -> Result<(Device, DeviceKey), String> {
    let missing = || {
        format!(
            "This device has not joined a relay yet ({}). Run: relay join <invite link>",
            paths.home.display()
        )
    };
    let device: Device = read_json(&paths.device()).ok_or_else(missing)?;
    let key = device_key(paths)?.ok_or_else(missing)?;
    Ok((device, key))
}

/// The device [`load`] would give, for showing it: files that did not change are not read
/// again, and the key is only checked, never kept.
pub(crate) fn joined(paths: &Paths) -> Option<Arc<Device>> {
    static DEVICES: Cache<Device> = Cache::new();
    static KEYS_OK: Cache<()> = Cache::new();
    let device = DEVICES.get(&paths.device(), |raw| serde_json::from_slice(raw).ok())?;
    let has_key = if key_in_keychain() {
        device_key(paths).is_ok_and(|k| k.is_some())
    } else {
        KEYS_OK
            .get(&paths.key(), |raw| parse_key(raw).map(|_| ()))
            .is_some()
    };
    has_key.then_some(device)
}

/// Validates a gateway profile identifier (`"default"` for legacy `<home>/device.json`, or a
/// short alphanumeric/underscore/dash id under `<home>/gateways/<id>/`).
pub fn gateway_paths(base: &Paths, id: &str) -> Result<Paths, String> {
    if id.is_empty() || id == "default" {
        return Ok(base.clone());
    }
    if id.len() > 32
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("Invalid gateway profile ID".into());
    }
    Ok(Paths {
        home: base.home.join("gateways").join(id),
    })
}

/// Allocates a new gateway profile id (`"default"` when no legacy gateway exists yet, else a
/// unique `g_<hex>` folder under `<home>/gateways/`).
pub fn new_gateway_id(base: &Paths) -> String {
    if !base.device().exists() {
        return "default".into();
    }
    for _ in 0..16 {
        let id = format!("g_{}", protocol::token_hex(4));
        if !base.home.join("gateways").join(&id).exists() {
            return id;
        }
    }
    format!("g_{}", protocol::token_hex(8))
}

/// Lists all saved gateway profile IDs (`"default"` + `<home>/gateways/*/` containing `device.json`).
pub fn list_gateway_ids(base: &Paths) -> Vec<String> {
    let mut ids = Vec::new();
    if base.device().exists() {
        ids.push("default".into());
    }
    let dir = base.home.join("gateways");
    if let Ok(rd) = fs::read_dir(&dir) {
        let mut extra: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.path().join("device.json").exists())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|id| gateway_paths(base, id).is_ok())
            .collect();
        extra.sort();
        ids.extend(extra);
    }
    ids
}

/// Returns the active gateway profile ID from `app.json`, falling back to the first saved gateway.
pub fn active_gateway_id(base: &Paths) -> Option<String> {
    let saved = read_json::<serde_json::Value>(&base.home.join("app.json"))
        .map(|v| saved_gateway_id(&v))
        .unwrap_or_default();
    has_gateway(base, &saved)
        .then_some(saved)
        .or_else(|| list_gateway_ids(base).into_iter().next())
}

/// The gateway `app.json` names, whatever else in it is not understood; empty for none.
pub(crate) fn saved_gateway_id(app: &serde_json::Value) -> String {
    app["active_gateway"].as_str().unwrap_or_default().into()
}

/// Whether `id` names a gateway profile that is still there.
pub(crate) fn has_gateway(base: &Paths, id: &str) -> bool {
    !id.is_empty() && gateway_paths(base, id).is_ok_and(|gp| gp.device().exists())
}

/// Returns the `Paths` for the active saved gateway profile (or `base` if none is saved).
pub fn active_gateway_paths(base: &Paths) -> Paths {
    active_gateway_id(base)
        .and_then(|id| gateway_paths(base, &id).ok())
        .unwrap_or_else(|| base.clone())
}

/// Loads the active saved gateway's device and key.
pub fn load_active(base: &Paths) -> Result<(Device, DeviceKey), String> {
    load(&active_gateway_paths(base))
}

/// Removes a saved gateway profile's device credentials and directory (for non-default profiles).
pub fn delete_gateway_profile(base: &Paths, id: &str) -> Result<(), String> {
    let gp = gateway_paths(base, id)?;
    clear_device(&gp)?;
    if !id.is_empty() && id != "default" {
        let _ = fs::remove_dir_all(&gp.home);
    }
    Ok(())
}

/// Where the device key is kept: the login keychain on macOS (unless `RELAY_KEY_STORE=file`),
/// a mode-600 file elsewhere.
pub fn key_in_keychain() -> bool {
    cfg!(target_os = "macos") && std::env::var("RELAY_KEY_STORE").as_deref() != Ok("file")
}

/// The keychain item of the device key: this service, and the app home as the account.
pub const KEY_SERVICE: &str = "Agent Relay device key";

fn key_account(paths: &Paths) -> String {
    paths.home.to_string_lossy().into_owned()
}

/// Keys read from the keychain this run, and keychain refusals with their time, so the app
/// (which looks every second) asks the keychain once, not every time.
type KeyCache = std::collections::HashMap<PathBuf, Result<[u8; 32], (std::time::Instant, String)>>;
static KEYS: std::sync::Mutex<Option<KeyCache>> = std::sync::Mutex::new(None);
/// A keychain refusal is asked again after this long.
const KEYCHAIN_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

fn cached_key(paths: &Paths) -> Option<Result<DeviceKey, String>> {
    let keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
    match keys.as_ref()?.get(&paths.home)? {
        Ok(secret) => Some(Ok(DeviceKey::from_bytes(secret))),
        Err((at, why)) if at.elapsed() < KEYCHAIN_RETRY => Some(Err(why.clone())),
        Err(_) => None,
    }
}

fn cache_key(paths: &Paths, value: Result<[u8; 32], String>) {
    let mut keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
    let value = value.map_err(|why| (std::time::Instant::now(), why));
    keys.get_or_insert_with(Default::default)
        .insert(paths.home.clone(), value);
}

fn parse_key(text: &[u8]) -> Option<DeviceKey> {
    use base64::Engine as _;
    let text = std::str::from_utf8(text).ok()?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .ok()?;
    let secret: [u8; 32] = bytes.try_into().ok()?;
    Some(DeviceKey::from_bytes(&secret))
}

fn key_text(key: &DeviceKey) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(key.secret_bytes())
}

/// The device key. Ok(None): this device has not joined. On macOS a `device.key` file is
/// moved into the keychain when the keychain takes it (the file is newer: it is written
/// only when the keychain refused), and the keychain is read otherwise. Err: the keychain
/// refused and there is no file.
pub fn device_key(paths: &Paths) -> Result<Option<DeviceKey>, String> {
    if !key_in_keychain() {
        return Ok(load_key(&paths.key()));
    }
    device_key_in(paths, &crate::keychain::Keychain::from_env())
}

fn device_key_in(
    paths: &Paths,
    kc: &crate::keychain::Keychain,
) -> Result<Option<DeviceKey>, String> {
    if let Some(file) = load_key(&paths.key()) {
        if matches!(cached_key(paths), Some(Err(_))) {
            return Ok(Some(file)); // the keychain refused a minute ago: the file it is
        }
        let account = key_account(paths);
        let moved = kc
            .set(
                KEY_SERVICE,
                &account,
                KEY_SERVICE,
                key_text(&file).as_bytes(),
            )
            .and_then(|_| kc.find(KEY_SERVICE, Some(&account)))
            .map(|back| parse_key(&back).is_some_and(|b| b.public_b64() == file.public_b64()));
        match moved {
            Ok(true) => {
                let _ = fs::remove_file(paths.key());
                cache_key(paths, Ok(file.secret_bytes()));
                crate::say("the device key moved from its file into the keychain");
            }
            Ok(false) => cache_key(paths, Err("the keychain kept a different key".into())),
            Err(e) => cache_key(paths, Err(e.to_string())),
        }
        return Ok(Some(file));
    }
    if let Some(cached) = cached_key(paths) {
        return cached.map(Some);
    }
    match kc.find(KEY_SERVICE, Some(&key_account(paths))) {
        Ok(text) => match parse_key(&text) {
            Some(key) => {
                cache_key(paths, Ok(key.secret_bytes()));
                Ok(Some(key))
            }
            None => Err(
                "The device key in the keychain is damaged. Join again with a new invite.".into(),
            ),
        },
        Err(crate::keychain::Error::NotFound) => Ok(None),
        Err(e) => {
            let why = format!("Cannot read the device key ({e}).");
            cache_key(paths, Err(why.clone()));
            Err(why)
        }
    }
}

/// Saves a new device key: into the keychain on macOS (and removes an older `device.key`),
/// else, or when the keychain refuses, into `device.key` (mode 600). Returns where it went,
/// for the person.
pub fn store_device_key(paths: &Paths, key: &DeviceKey) -> io::Result<String> {
    store_device_key_in(
        paths,
        key,
        key_in_keychain()
            .then(crate::keychain::Keychain::from_env)
            .as_ref(),
    )
}

fn store_device_key_in(
    paths: &Paths,
    key: &DeviceKey,
    kc: Option<&crate::keychain::Keychain>,
) -> io::Result<String> {
    if let Some(kc) = kc {
        let account = key_account(paths);
        match kc.set(KEY_SERVICE, &account, KEY_SERVICE, key_text(key).as_bytes()) {
            Ok(()) => {
                let _ = fs::remove_file(paths.key());
                cache_key(paths, Ok(key.secret_bytes()));
                return Ok(format!("the login keychain (\"{KEY_SERVICE}\")"));
            }
            Err(e) => crate::say(&format!("device key: {e}; keeping it in a file instead")),
        }
    }
    save_key(&paths.key(), key)?;
    cache_key(paths, Ok(key.secret_bytes()));
    Ok(paths.key().display().to_string())
}

/// Where the device key is, for the person: its file when there is one, else the keychain.
pub fn key_place(paths: &Paths) -> String {
    if key_in_keychain() && !paths.key().exists() {
        return format!("the login keychain (\"{KEY_SERVICE}\")");
    }
    paths.key().display().to_string()
}

/// Removes the cached and stored device key (both `device.key` and the macOS login keychain item).
pub fn delete_device_key(paths: &Paths) -> Result<(), String> {
    {
        let mut keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = keys.as_mut() {
            map.remove(&paths.home);
        }
    }
    if let Err(e) = fs::remove_file(paths.key()) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(format!("Cannot remove device key: {e}"));
        }
    }
    if key_in_keychain() {
        crate::keychain::Keychain::from_env()
            .delete(KEY_SERVICE, &key_account(paths))
            .map_err(|e| format!("Cannot remove device key from keychain: {e}"))?;
    }
    Ok(())
}

/// Clears this computer's saved gateway membership (`device.json`, device key, and `owner.json`).
/// Local provider logins and any separate Private Circle state are left untouched.
pub fn clear_device(paths: &Paths) -> Result<(), String> {
    for path in [paths.device(), paths.owner()] {
        if let Err(e) = fs::remove_file(&path) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(format!("Cannot remove {}: {e}", path.display()));
            }
        }
    }
    delete_device_key(paths)
}

pub fn load_key(path: &Path) -> Option<DeviceKey> {
    parse_key(&fs::read(path).ok()?)
}

pub fn save_key(path: &Path, key: &DeviceKey) -> io::Result<()> {
    private_write(path, format!("{}\n", key_text(key)).as_bytes())
}

/// `local.json`: the key apps send the local proxy of `relay serve`, and the port it last
/// listened on (so `relay account` finds a proxy started with `--port`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Local {
    #[serde(default)]
    pub local_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

pub fn new_local_key() -> String {
    format!("relay-local-{}", protocol::token_urlsafe(24))
}

/// `local.json`, with a key made (and saved) when it has none or `renew` asks for a new one.
pub fn local_settings(paths: &Paths, renew: bool) -> io::Result<Local> {
    let mut local: Local = read_json(&paths.local()).unwrap_or_default();
    if renew || !local.local_key.starts_with("relay-local-") {
        local.local_key = new_local_key();
        write_json(&paths.local(), &local)?;
    }
    Ok(local)
}

/// Records the port the local proxy listens on, in `local.json`.
pub fn save_local_port(paths: &Paths, port: u16) -> io::Result<()> {
    let mut local: Local = read_json(&paths.local()).unwrap_or_default();
    if local.port != Some(port) {
        local.port = Some(port);
        write_json(&paths.local(), &local)?;
    }
    Ok(())
}

/// This device's name, for the dashboard: the host name (on macOS the computer's name from
/// System Settings, as Finder shows it). Asked once per run: on macOS it starts a program.
pub fn host_name() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(read_host_name).clone()
}

fn read_host_name() -> String {
    let name = mac_computer_name()
        .or_else(|| fs::read_to_string("/etc/hostname").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_default();
    let name: String = name.trim().chars().filter(|c| !c.is_control()).collect();
    if name.is_empty() {
        "device".into()
    } else {
        name.chars().take(64).collect()
    }
}

fn mac_computer_name() -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let name = String::from_utf8(out.stdout).ok()?;
    (out.status.success() && !name.trim().is_empty()).then_some(name)
}

pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_writers_never_share_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let text = |n: usize| vec![b'a' + n as u8; 20_000 + n];
        std::thread::scope(|s| {
            for n in 0..8 {
                let path = &path;
                s.spawn(move || {
                    for _ in 0..10 {
                        private_write(path, &text(n)).unwrap();
                    }
                });
            }
        });
        let got = fs::read(&path).unwrap();
        assert!((0..8).any(|n| got == text(n)), "one whole write wins");
        // A write that fails leaves the old file and nothing else.
        let blocked = dir.path().join("folder");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("x"), b"x").unwrap();
        assert!(private_write(&blocked, b"no").is_err());
        let mut left: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["folder", "state.json"]);
    }

    #[test]
    fn a_damaged_file_is_not_a_missing_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.json");
        assert!(matches!(read_state::<Local>(&path), Ok(None)));
        fs::write(&path, b"{\"local_key\": \"rel").unwrap();
        assert!(matches!(read_state::<Local>(&path), Err(BadFile::Corrupt)));
        let kept = quarantine(&path).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(&kept).unwrap(), b"{\"local_key\": \"rel");
        assert!(kept
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("local.json.corrupt-"));
    }

    #[test]
    fn one_pool_at_a_time_holds_the_logins() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
        };
        let circle = ActivePool::circle(&paths, "default").unwrap();
        assert!(ActivePool::circle(&paths, "c_1").is_err());
        assert!(ActivePool::gateway(&paths, "default").is_err());
        drop(circle);
        // Processes sharing with one gateway: the gateway keeps one of them itself.
        let a = ActivePool::gateway(&paths, "default").unwrap();
        let b = ActivePool::gateway(&paths, "default").unwrap();
        assert!(ActivePool::gateway(&paths, "g_2").is_err());
        assert!(ActivePool::circle(&paths, "default").is_err());
        drop((a, b));
        ActivePool::circle(&paths, "c_1").unwrap();
    }

    #[test]
    fn private_files_are_mode_600() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("device.key");
        let key = DeviceKey::generate();
        save_key(&path, &key).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        // Windows: the folder made for the key has an access list of its own (nothing
        // inherited from the temp folder above), for the person, SYSTEM and Administrators.
        #[cfg(windows)]
        for p in [path.parent().unwrap(), path.as_path()] {
            let out = std::process::Command::new("icacls")
                .arg(p)
                .output()
                .unwrap();
            let acl = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{acl}");
            for other in [
                "Everyone",
                "BUILTIN\\Users",
                "Authenticated Users",
                "CREATOR OWNER",
            ] {
                assert!(!acl.contains(other), "{other} in {acl}");
            }
            assert!(acl.contains("NT AUTHORITY\\SYSTEM"), "{acl}");
            if p.is_dir() {
                assert!(!acl.contains("(I)"), "nothing inherited: {acl}");
            }
        }
        assert_eq!(load_key(&path).unwrap().public_b64(), key.public_b64());
    }

    /// macOS: a `device.key` file moves into the keychain and is read back from there; a new
    /// key replaces it; a keychain that refuses leaves the file in place. A throwaway keychain
    /// file, never the login keychain.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_device_key_moves_into_the_keychain() {
        let t = crate::keychain::tests::Throwaway::new();
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().join("home"),
        };
        assert_eq!(
            device_key_in(&paths, &t.kc)
                .unwrap()
                .map(|k| k.public_b64()),
            None
        );
        let old = DeviceKey::generate();
        save_key(&paths.key(), &old).unwrap();
        let got = device_key_in(&paths, &t.kc).unwrap().unwrap();
        assert_eq!(got.public_b64(), old.public_b64());
        assert!(
            !paths.key().exists(),
            "the file is gone once the keychain holds the key"
        );
        KEYS.lock().unwrap().take();
        let back = device_key_in(&paths, &t.kc).unwrap().unwrap();
        assert_eq!(
            back.public_b64(),
            old.public_b64(),
            "read from the keychain"
        );

        let new = DeviceKey::generate();
        let place = store_device_key_in(&paths, &new, Some(&t.kc)).unwrap();
        assert!(place.contains("keychain"), "{place}");
        KEYS.lock().unwrap().take();
        assert_eq!(
            device_key_in(&paths, &t.kc).unwrap().unwrap().public_b64(),
            new.public_b64()
        );

        // A keychain that cannot be used: the key stays in its file.
        let gone = crate::keychain::Keychain {
            file: Some(dir.path().join("missing.keychain-db")),
        };
        let other = Paths {
            home: dir.path().join("other"),
        };
        let place = store_device_key_in(&other, &new, Some(&gone)).unwrap();
        assert_eq!(place, other.key().display().to_string());
        KEYS.lock().unwrap().take();
        assert_eq!(
            device_key_in(&other, &gone).unwrap().unwrap().public_b64(),
            new.public_b64()
        );
        assert!(other.key().exists());
    }
}
