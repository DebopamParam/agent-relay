//! One running app session: the link to the gateway, and with it sharing (as `relay share`)
//! and the local proxy (as `relay serve`), either or both. The `relay` binary and the
//! desktop app both start their work through [`Session::start`], so they behave the same.

use crate::config::{self, Device, Paths};
use crate::donor::{Donor, Logins, Settings};
use crate::link::{Fatal, Link};
use crate::login_finder::{primary_folder, Folder};
use crate::proxy::{self, Proxy};
use crate::{launch, panel, refresh};
use protocol::DeviceKey;
use provider::Provider;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;

/// What to run.
#[derive(Clone, Debug)]
pub struct Options {
    /// Share this device's logins.
    pub share: bool,
    /// Keep the local proxy on `port` for apps that start the CLI themselves.
    pub serve: bool,
    pub slots: u32,
    pub stop_at: f64,
    pub port: u16,
    /// The owner page's port, or None for no page.
    pub panel_port: Option<u16>,
    /// Make a new local proxy key.
    pub new_key: bool,
    /// Renew a shared login near its expiry ("Keep logins fresh").
    pub refresh: bool,
    /// Refuse to share with no login on the device. The app leaves it off: sharing then
    /// starts by itself once the person signs in.
    pub require_login: bool,
    pub disabled_defaults: Vec<Provider>,
    pub folders: Vec<Folder>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            share: false,
            serve: false,
            slots: 2,
            stop_at: 100.0,
            port: config::SERVE_PORT,
            panel_port: None,
            new_key: false,
            refresh: true,
            require_login: true,
            disabled_defaults: Vec::new(),
            folders: Vec::new(),
        }
    }
}

/// Why a session could not start. The text is for the person.
#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    NotInvitedToShare,
    NotInvitedToUse,
    NoLogins,
    /// The local proxy's port is taken.
    Port(u16, String),
    Other(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::NotInvitedToShare => f.write_str(
                "This device was not invited to share. Ask the admin for an invite that shares.",
            ),
            StartError::NotInvitedToUse => f.write_str(
                "This device was not invited to use the pool. Ask the admin for an invite that does.",
            ),
            StartError::NoLogins => f.write_str(
                "No Codex, Claude Code, or Antigravity login on this device. Sign in to at least one first.",
            ),
            StartError::Port(port, e) => write!(
                f,
                "Cannot listen on 127.0.0.1:{port} ({e}). Is serve already running? Choose another port with --port."
            ),
            StartError::Other(e) => f.write_str(e),
        }
    }
}

/// The local proxy of a session.
#[derive(Clone, Debug)]
pub struct Served {
    pub url: String,
    pub key: String,
}

pub struct Session {
    pub device: Device,
    pub link: Arc<Link>,
    pub donor: Option<Arc<Donor>>,
    pub served: Option<Served>,
    /// The owner page's port, when it started.
    pub panel_port: Option<u16>,
    runner: JoinHandle<Fatal>,
    tasks: Vec<JoinHandle<()>>,
    /// Held while this session shares, so that no circle shares the same logins.
    active: Option<config::ActivePool>,
}

impl Session {
    /// Starts the link and what `opts` asks for.
    pub async fn start(
        paths: &Paths,
        device: Device,
        key: DeviceKey,
        opts: &Options,
    ) -> Result<Session, StartError> {
        if opts.share && !device.shares() {
            return Err(StartError::NotInvitedToShare);
        }
        if opts.serve && !device.uses() {
            return Err(StartError::NotInvitedToUse);
        }
        let active = if opts.share {
            Some(take_logins(paths).await.map_err(StartError::Other)?)
        } else {
            None
        };
        let mut tasks = Vec::new();
        let settings = Settings {
            slots: opts.slots.clamp(1, protocol::messages::MAX_SLOTS),
            stop_at: opts.stop_at,
        };
        let mut accounts = BTreeMap::new();
        let donor = if opts.share {
            let logins = Logins::from_env();
            let mut donor = Donor::new(
                paths.clone(),
                device.gateway.clone(),
                logins,
                settings.clone(),
            )
            .map_err(StartError::Other)?;
            donor
                .providers
                .retain(|p| !opts.disabled_defaults.contains(p));
            let donor = Arc::new(donor);
            let mut seen_paths = HashSet::new();
            for &p in &donor.providers {
                let folder = primary_folder(&donor.logins, p);
                seen_paths.insert((p, canonical(&folder)));
            }
            let mut identities: Vec<_> = donor
                .current_logins()
                .into_iter()
                .map(|p| (p, donor.logins.identity(p)))
                .collect();
            for folder in &opts.folders {
                if !seen_paths.insert((folder.provider, canonical(folder))) {
                    continue;
                }
                let mut account = Donor::new_account(
                    paths.clone(),
                    device.gateway.clone(),
                    folder.clone(),
                    settings.clone(),
                )
                .map_err(StartError::Other)?;
                if !account.current_logins().is_empty() {
                    let identity = account.logins.identity(folder.provider);
                    if identities
                        .iter()
                        .any(|(p, id)| *p == folder.provider && id.same_account(&identity))
                    {
                        continue;
                    }
                    identities.push((folder.provider, identity));
                }
                if accounts.len() == protocol::messages::MAX_ACCOUNTS {
                    return Err(StartError::Other(
                        "Too many extra login folders for this device.".into(),
                    ));
                }
                account.changed = donor.changed.clone();
                account.default_donor = Some(donor.clone());
                accounts.insert(folder.key(), Arc::new(account));
            }
            if opts.require_login
                && donor.current_logins().is_empty()
                && accounts.values().all(|a| a.current_logins().is_empty())
            {
                return Err(StartError::NoLogins);
            }
            Some(donor)
        } else {
            None
        };
        let mut link = Link::new(device.clone(), key, donor.clone()).map_err(StartError::Other)?;
        link.accounts = accounts;
        let link = Arc::new(link);

        let mut panel_port = None;
        if let Some(donor) = &donor {
            if let Some(pp) = opts.panel_port {
                match tokio::net::TcpListener::bind(("127.0.0.1", pp)).await {
                    Ok(l) => {
                        panel_port = Some(pp);
                        tasks.push(tokio::spawn(panel::serve(l, donor.clone(), pp)));
                    }
                    Err(e) => crate::say(&format!("! owner page not started: port {pp}: {e}")),
                }
            }
        }

        let mut served = None;
        if opts.serve {
            let _ = crate::skill::ensure(paths);
            let local = config::local_settings(paths, opts.new_key)
                .map_err(|e| StartError::Other(format!("Cannot save the local key: {e}")))?;
            let listener = match proxy::bind(opts.port).await {
                Ok(l) => l,
                Err(e) => {
                    for t in &tasks {
                        t.abort();
                    }
                    return Err(StartError::Port(opts.port, e.to_string()));
                }
            };
            let _ = config::save_local_port(paths, opts.port);
            let url = format!("http://127.0.0.1:{}", opts.port);
            let _ = launch::ensure_profiles(paths, config::DEFAULT_MODEL);
            launch::codex_serve_profile(paths, &url)
                .map_err(|e| StartError::Other(format!("Cannot write the Codex profile: {e}")))?;
            let proxy = Arc::new(Proxy {
                link: link.clone(),
                key: local.local_key.clone(),
                paths: paths.clone(),
            });
            tasks.push(tokio::spawn(async move {
                let _ = proxy::serve(listener, proxy).await;
            }));
            served = Some(Served {
                url,
                key: local.local_key,
            });
        }

        for donor in link.donor.iter().chain(link.accounts.values()) {
            let account = donor.folder.as_ref().map(Folder::key);
            if donor.providers.contains(&Provider::Antigravity)
                && !link.hosted.has(Provider::Antigravity, account.as_deref())
            {
                tasks.push(tokio::spawn(crate::antigravity::watch(donor.clone())));
            }
            if opts.refresh {
                tasks.push(tokio::spawn(refresh::watch(donor.clone())));
            }
            if let Some(target) = donor.codex_usage_target.as_ref().filter(|_| {
                donor.providers.contains(&Provider::Codex)
                    && !link.hosted.has(Provider::Codex, account.as_deref())
            }) {
                tasks.push(tokio::spawn(crate::codex_usage::watch(
                    donor.clone(),
                    target.clone(),
                )));
            }
            let donor = donor.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    donor.reload_owner();
                }
            }));
        }
        let runner = tokio::spawn(link.clone().run());
        Ok(Session {
            device,
            link,
            donor,
            served,
            panel_port,
            runner,
            tasks,
            active,
        })
    }

    /// Waits until the link stops for good (refused, too old, removed).
    pub async fn wait(&mut self) -> Option<Fatal> {
        (&mut self.runner).await.ok()
    }

    /// Ends the link (the socket closes normally), sharing and the proxy. Running jobs and
    /// requests stop with it.
    pub async fn stop(mut self) {
        self.link.shutdown();
        if tokio::time::timeout(Duration::from_secs(3), &mut self.runner)
            .await
            .is_err()
        {
            self.runner.abort();
        }
        for t in self.tasks {
            t.abort();
        }
        for donor in self.link.donor.iter().chain(self.link.accounts.values()) {
            donor.drop_all();
        }
        drop(self.active);
    }
}

/// Takes the logins for the active gateway. A circle that was just stopped may need a moment
/// to let go.
async fn take_logins(paths: &Paths) -> Result<config::ActivePool, String> {
    let id = config::active_gateway_id(paths).unwrap_or_else(|| "default".into());
    let mut left = 20;
    loop {
        match config::ActivePool::gateway(paths, &id) {
            Err(_) if left > 0 => left -= 1,
            other => return other,
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn canonical(folder: &Folder) -> std::path::PathBuf {
    folder
        .path
        .canonicalize()
        .unwrap_or_else(|_| folder.path.clone())
}
