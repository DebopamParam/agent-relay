//! Agent Relay app core (v2, build plan M3): the library under the headless `relay` binary,
//! and later under the desktop app.
//!
//! - [`account`]: `relay account` (the relay as a separate account in other apps) and its
//!   check.
//! - [`config`]: the app home, the device it joined as, its key (mode 600).
//! - [`join`]: `relay join <invite link>`.
//! - [`link`]: the one WebSocket to the gateway, with reconnect, status and flow control.
//! - [`donor`]: sharing this device's logins, as donor.py, over the socket.
//! - [`refresh`]: renewing a shared login near its expiry with the agent's own CLI, in place.
//! - [`proxy`]: the local proxy Codex and Claude Code talk to, as consumer.py's.
//! - [`launch`]: the relay profiles and starting an agent.
//! - [`panel`]: the owner's page on the device.
//! - [`usage`]: this device's own use of the pool.
//! - [`skill`]: the `agent-relay-account` skill, kept in the app's home for coding agents.
//! - [`session`]: one running session (link, sharing, local proxy), as `relay share` and the
//!   desktop app start it.
//! - [`obs`]: error reports (scrubbed, queued, sent over the socket).
//! - [`logs`]: "Send logs": the zip and its upload to the gateway.
//! - [`zip`]: the zip writer.
//! - [`windows`]: Windows: private files by access list, the `relay` command on the PATH.

pub mod account;
pub mod alerts;
mod antigravity;
pub mod circle;
mod codex_usage;
pub mod config;
pub mod donor;
pub mod engine;
mod home;
pub mod hosted;
pub mod join;
pub mod keychain;
pub mod launch;
pub mod link;
pub mod logic;
pub mod login_finder;
pub mod logs;
pub use upstream::net;
pub mod obs;
pub mod panel;
pub mod proxy;
pub mod refresh;
pub mod session;
pub mod skill;
mod stamp;
pub mod usage;
pub mod web;
pub mod windows;
pub mod zip;

use std::io::Write as _;
use std::sync::{Mutex, OnceLock};

/// The log file of the desktop app, when [`log_to`] set one.
static LOG: OnceLock<Mutex<std::fs::File>> = OnceLock::new();
static LOG_PATH: OnceLock<std::path::PathBuf> = OnceLock::new();
/// A log file is cut to its last half when it grows past this.
pub const LOG_LIMIT: u64 = 2 * 1024 * 1024;

/// Also writes every [`say`] line to `path` (mode 600), for "Send logs". The lines carry ids,
/// counts and timings, never prompts or secrets, as on the terminal.
pub fn log_to(path: &std::path::Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        config::make_dir(dir)?;
    }
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > LOG_LIMIT {
        let old = std::fs::read(path)?;
        let keep = &old[old.len() / 2..];
        let cut = keep.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
        config::private_write(path, &keep[cut..])?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    let _ = LOG.set(Mutex::new(file));
    let _ = LOG_PATH.set(path.to_path_buf());
    Ok(())
}

/// The file [`log_to`] writes, if it was called.
pub fn log_path() -> Option<&'static std::path::Path> {
    LOG_PATH.get().map(|p| p.as_path())
}

/// Every line [`say`] wrote in this test process, which is what a log file would hold.
#[cfg(test)]
pub(crate) static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A line on the terminal, with the time (UTC), as donor.py's `say`.
pub fn say(text: &str) {
    let t = config::now() as u64 % 86400;
    let line = format!("{:02}:{:02}:{:02} {text}", t / 3600, (t / 60) % 60, t % 60);
    println!("{line}");
    #[cfg(test)]
    SAID.lock().unwrap().push(line.clone());
    if let Some(log) = LOG.get() {
        if let Ok(mut f) = log.lock() {
            let _ = writeln!(f, "{line}");
        }
    }
}
