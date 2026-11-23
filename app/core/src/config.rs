//! Where the app keeps its files, and the device it joined as.
//!
//! The app home is `$RELAY_APP_HOME`, else `$XDG_CONFIG_HOME/agent-relay`, else
//! `~/.config/agent-relay`. It holds:
//!
//! - `device.json`: the gateway, device id, person and roles (no secret);
//! - `device.key`: the Ed25519 device key, base64, mode 600;
//! - `local.json`: the local proxy key of `relay serve`, mode 600;
//! - `owner.json`: the owner's pauses and limits and the owner page key, mode 600;
//! - `usage.json`: this device's own requests through the pool (counts, no content);
//! - `codex/`, `claude/`, `codex-serve/`: the relay profiles the agents run with. The
//!   person's own `~/.codex` and `~/.claude` are never read or written for use of the pool.

use protocol::messages::Role;
use protocol::DeviceKey;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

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

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The files of one app home.
#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
}

impl Paths {
    pub fn from_env() -> Paths {
        let home = if let Some(h) = std::env::var_os("RELAY_APP_HOME") {
            PathBuf::from(h)
        } else if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty()) {
            PathBuf::from(x).join("agent-relay")
        } else {
            home_dir().join(".config").join("agent-relay")
        };
        Paths { home }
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
/// 600, so a reader never sees half a file and nobody else can read it.
pub fn private_write(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        make_dir(dir)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f = open_private(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

#[cfg(unix)]
fn open_private(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // An older file of the same name keeps its mode through O_CREAT; set it again.
    use std::os::unix::fs::PermissionsExt as _;
    f.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(f)
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> io::Result<fs::File> {
    // TODO(M4): restrict the file to the user with an ACL on Windows.
    fs::File::create(path)
}

pub fn make_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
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

/// The joined device and its key, or a message saying how to join.
pub fn load(paths: &Paths) -> Result<(Device, DeviceKey), String> {
    let missing = || {
        format!(
            "This device has not joined a relay yet ({}). Run: relay join <invite link>",
            paths.home.display()
        )
    };
    let device: Device = read_json(&paths.device()).ok_or_else(missing)?;
    let key = load_key(&paths.key()).ok_or_else(missing)?;
    Ok((device, key))
}

pub fn load_key(path: &Path) -> Option<DeviceKey> {
    use base64::Engine as _;
    let text = fs::read_to_string(path).ok()?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .ok()?;
    let secret: [u8; 32] = bytes.try_into().ok()?;
    Some(DeviceKey::from_bytes(&secret))
}

pub fn save_key(path: &Path, key: &DeviceKey) -> io::Result<()> {
    use base64::Engine as _;
    let text = base64::engine::general_purpose::STANDARD.encode(key.secret_bytes());
    private_write(path, format!("{text}\n").as_bytes())
}

/// `local.json`: the key apps send the local proxy of `relay serve`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Local {
    #[serde(default)]
    pub local_key: String,
}

pub fn new_local_key() -> String {
    format!("relay-local-{}", protocol::token_urlsafe(24))
}

/// This device's name, for the dashboard: the host name.
pub fn host_name() -> String {
    let name = fs::read_to_string("/etc/hostname")
        .ok()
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
        assert_eq!(load_key(&path).unwrap().public_b64(), key.public_b64());
    }
}
