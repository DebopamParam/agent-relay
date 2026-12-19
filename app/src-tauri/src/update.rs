//! App updates from the gateway (M5).
//!
//! The app asks the gateway it joined, at
//! `<gateway>/v2/update/{{target}}/{{arch}}/{{current_version}}?bundle={{bundle_type}}`, which
//! answers 204 (nothing newer) or the newer release's address and signature. Tauri's updater
//! plugin downloads it and checks the signature against the public key built into this app
//! (`plugins.updater.pubkey`, set by `app/build-linux.sh`), and that the signature was made
//! for the version the gateway announced. A gateway can withhold an update, never install
//! one: it holds no signing key (S5 in docs/SECURITY.md).
//!
//! A build without a public key has no updater; the window then sends people to the
//! gateway's download page.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Runtime, Url};
use tauri_plugin_updater::{Error, Update, UpdaterExt as _};

/// The updater's address on a gateway; the plugin fills in the `{{...}}`.
pub fn endpoint(gateway: &str) -> Result<Url, String> {
    let base = gateway.trim_end_matches('/');
    format!(
        "{base}/v2/update/{{{{target}}}}/{{{{arch}}}}/{{{{current_version}}}}?bundle={{{{bundle_type}}}}"
    )
    .parse()
    .map_err(|_| format!("Not a gateway address: {gateway}"))
}

/// One line a person can act on.
pub fn explain(e: Error) -> String {
    match e {
        Error::Minisign(_)
        | Error::Base64(_)
        | Error::SignatureUtf8(_)
        | Error::SignedVersionMismatch { .. }
        | Error::MissingSignedVersion => {
            "The update's signature does not match this app's key, so it was not installed. Tell the admin.".into()
        }
        Error::InsecureTransportProtocol => {
            "Updates need the update server on https. Download the new version manually.".into()
        }
        Error::InvalidUpdaterFormat => "The update is not an installer for this computer.".into(),
        Error::DebInstallFailed | Error::PackageInstallFailed | Error::AuthenticationFailed => {
            "The package could not be installed. Download it manually and open it.".into()
        }
        other => format!("Could not update: {other}"),
    }
}

/// Whether there is a newer release on `gateway`. `exe` overrides the file an AppImage
/// update replaces (tests).
pub async fn check<R: Runtime>(
    app: &AppHandle<R>,
    gateway: &str,
    exe: Option<&Path>,
) -> Result<Option<Update>, String> {
    let mut builder = app
        .updater_builder()
        .endpoints(vec![endpoint(gateway)?])
        .map_err(explain)?;
    if let Some(p) = exe {
        builder = builder.executable_path(p);
    }
    // Windows: the plugin starts the installer (`/UPDATE`, which closes this app, installs over
    // it for this user and starts it again) and exits the process itself.
    if cfg!(windows) {
        builder =
            builder.on_before_exit(|| relay_core::say("■ updating: the installer takes over"));
    }
    builder
        .build()
        .map_err(explain)?
        .check()
        .await
        .map_err(explain)
}

/// Downloads, checks and installs the newer release, if any: Ok(Some(version)) when one was
/// installed (the app then restarts into it).
pub async fn install<R: Runtime>(
    app: &AppHandle<R>,
    gateway: &str,
    exe: Option<&Path>,
) -> Result<Option<String>, String> {
    let Some(update) = check(app, gateway, exe).await? else {
        return Ok(None);
    };
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(explain)?;
    Ok(Some(update.version))
}

#[derive(Clone, Debug, Default)]
struct St {
    checking: bool,
    installing: bool,
    /// The newer version the gateway offers.
    available: Option<String>,
    notes: Option<String>,
    checked_at: Option<f64>,
    checked_ok_at: Option<f64>,
    error: Option<String>,
}

/// What the window shows about updates.
pub struct Updates {
    /// The updater plugin is there: this build has a public key.
    pub enabled: bool,
    /// The installed file an AppImage update replaces; None: the running one.
    pub exe: Option<PathBuf>,
    st: Mutex<St>,
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

impl Updates {
    pub fn new(enabled: bool) -> Updates {
        Updates {
            enabled,
            exe: None,
            st: Mutex::new(St::default()),
        }
    }

    /// Installs over `exe` in place of the running file (tests).
    pub fn with_exe(mut self, exe: PathBuf) -> Updates {
        self.exe = Some(exe);
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn view(&self) -> Value {
        let s = self.lock().clone();
        json!({
            "enabled": self.enabled, "checking": s.checking, "installing": s.installing,
            "available": s.available, "notes": s.notes, "checked_at": s.checked_at,
            "checked_ok_at": s.checked_ok_at, "error": s.error,
        })
    }

    /// Clears cached check status when the update source changes.
    pub fn reset(&self) {
        let mut s = self.lock();
        if !s.installing {
            *s = St::default();
        }
    }

    /// Asks the gateway; remembers the answer for the window.
    pub async fn refresh<R: Runtime>(&self, app: &AppHandle<R>, gateway: &str) -> Value {
        if !self.enabled {
            return self.view();
        }
        self.lock().checking = true;
        let got = check(app, gateway, self.exe.as_deref()).await;
        {
            let mut s = self.lock();
            s.checking = false;
            s.checked_at = Some(now());
            match got {
                Ok(Some(u)) => {
                    s.available = Some(u.version.clone());
                    s.notes = u.body.clone();
                    s.checked_ok_at = s.checked_at;
                    s.error = None;
                }
                Ok(None) => {
                    s.available = None;
                    s.notes = None;
                    s.checked_ok_at = s.checked_at;
                    s.error = None;
                }
                Err(e) => s.error = Some(e),
            }
        }
        self.view()
    }

    /// Installs what the gateway offers. Ok(true): installed, restart now.
    pub async fn install<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        gateway: &str,
    ) -> Result<bool, String> {
        if !self.enabled {
            return Err(
                "This build has no update key. Download the new version from the gateway's page."
                    .into(),
            );
        }
        {
            let mut s = self.lock();
            if s.installing {
                return Err("Already updating".into());
            }
            s.installing = true;
            s.error = None;
        }
        let got = install(app, gateway, self.exe.as_deref()).await;
        let mut s = self.lock();
        s.installing = false;
        match got {
            Ok(Some(_)) => Ok(true),
            Ok(None) => {
                s.available = None;
                let e = "No newer signed release is published on that update server yet.";
                s.error = Some(e.into());
                Err(e.into())
            }
            Err(e) => {
                s.error = Some(e.clone());
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_endpoint_carries_the_plugins_variables() {
        let url = endpoint("https://relay.example/").unwrap().to_string();
        assert!(url.starts_with("https://relay.example/v2/update/"), "{url}");
        for v in ["target", "arch", "current_version", "bundle_type"] {
            assert!(
                url.contains(&format!("{{{{{v}}}}}")) || url.contains(&format!("%7B%7B{v}%7D%7D")),
                "{url} lacks {v}"
            );
        }
        assert!(endpoint("not a url").is_err());
    }
}
