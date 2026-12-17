//! `relay account` and `relay account check`: the relay as a separate Claude
//! Code or Codex account in apps that start the CLI themselves (T3 Code, herdr, Zed, editor
//! extensions, a shell alias), for people and for their coding agents.
//!
//! An account is a home folder and environment variables pointing at the local proxy of
//! `relay serve` (or the desktop app) on 127.0.0.1. [`accounts`] describes them, [`check`]
//! proves one end to end without spending tokens: the proxy answers, takes the local key,
//! the device is welcome at the gateway, and the gateway accepts the client name (a
//! `x-relay-check: client` request, answered before routing; see `docs/API.md`).
//!
//! The JSON of `--json` is versioned ([`SCHEMA`]) and documented in `docs/API.md`. It holds
//! the local key, which only opens the proxy on this computer (A9 in `docs/SECURITY.md`).

use crate::config::{self, Paths, TOKEN_ENV};
use crate::{launch, net};
use bytes::Bytes;
use provider::Provider;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The version of the `relay account` and `relay account check` JSON.
pub const SCHEMA: u32 = 1;

/// Exit codes of `relay account` and `relay account check`.
pub mod exit {
    pub const OK: u8 = 0;
    /// A file could not be written, or another error of this computer.
    pub const ERROR: u8 = 1;
    /// This computer has not joined a relay, or its invite does not use the pool.
    pub const NOT_SET_UP: u8 = 3;
    /// Nothing listens on the proxy's port: open the app or run `relay serve`.
    pub const PROXY_OFF: u8 = 4;
    /// The proxy answered but refused: another key, the device refused, the gateway away.
    pub const PROXY_REFUSED: u8 = 5;
    /// The gateway refuses the client name (Codex in an app: `RELAY_CODEX_CLIENTS`).
    pub const CLIENT_REFUSED: u8 = 6;
}

/// The header that makes a request through the proxy a check: the gateway answers whether
/// it accepts the client, and never routes it.
pub const CHECK_HEADER: &str = "x-relay-check";

/// One agent's relay account.
#[derive(Clone, Debug)]
pub struct Account {
    pub agent: Provider,
    pub home: PathBuf,
    /// In the order to set them.
    pub env: Vec<(&'static str, String)>,
}

/// The accounts for a proxy at `url` (`http://127.0.0.1:PORT`) with `key`.
pub fn account(paths: &Paths, agent: Provider, url: &str, key: &str) -> Account {
    match agent {
        Provider::Antigravity => Account {
            agent,
            home: paths.home.join("antigravity"),
            env: crate::antigravity::gateway_env(url, key),
        },
        Provider::Claude => {
            let home = paths.claude();
            let env = vec![
                ("CLAUDE_CONFIG_DIR", home.display().to_string()),
                ("ANTHROPIC_BASE_URL", format!("{url}/anthropic")),
                ("ANTHROPIC_AUTH_TOKEN", key.to_string()),
                ("ANTHROPIC_API_KEY", String::new()),
                ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".into()),
            ];
            Account { agent, home, env }
        }
        Provider::Codex => {
            let home = paths.codex_serve();
            let env = vec![
                ("CODEX_HOME", home.display().to_string()),
                (TOKEN_ENV, key.to_string()),
            ];
            Account { agent, home, env }
        }
    }
}

impl Account {
    fn cli(&self) -> &'static str {
        if self.agent == Provider::Antigravity {
            "agy"
        } else {
            self.agent.as_str()
        }
    }

    /// The name to give the account in an app.
    pub fn label(&self) -> &'static str {
        match self.agent {
            Provider::Claude => "Claude (relay)",
            Provider::Codex => "Codex (relay)",
            Provider::Antigravity => "Antigravity (relay)",
        }
    }

    /// The variable that names the home folder.
    pub fn home_env(&self) -> &'static str {
        match self.agent {
            Provider::Claude => "CLAUDE_CONFIG_DIR",
            Provider::Codex => "CODEX_HOME",
            Provider::Antigravity => "",
        }
    }

    /// Variables the account must not inherit from the app's environment: a personal
    /// credential or endpoint would take the account away from the relay.
    pub fn unset(&self) -> Vec<&'static str> {
        let own: &[&str] = match self.agent {
            Provider::Antigravity => return crate::antigravity::UNSET.to_vec(),
            Provider::Claude => &[
                "CLAUDE_CODE_OAUTH_TOKEN",
                "CLAUDE_CODE_USE_BEDROCK",
                "CLAUDE_CODE_USE_VERTEX",
            ],
            Provider::Codex => &[
                "OPENAI_API_KEY",
                "CODEX_API_KEY",
                "CODEX_ACCESS_TOKEN",
                "OPENAI_BASE_URL",
            ],
        };
        own.iter()
            .copied()
            .filter(|v| launch::SCRUB.contains(v) && !self.env.iter().any(|(k, _)| k == v))
            .collect()
    }

    /// `KEY=value` lines, as `relay serve` prints them (unquoted).
    pub fn env_lines(&self) -> Vec<String> {
        self.env.iter().map(|(k, v)| format!("{k}={v}")).collect()
    }

    /// One shell command line that starts the agent with this account: POSIX `env`, or on
    /// Windows a PowerShell line.
    pub fn command(&self) -> String {
        if cfg!(windows) {
            return self.powershell_command();
        }
        let mut parts = vec!["env".to_string()];
        for v in self.unset() {
            parts.push(format!("-u {v}"));
        }
        for (k, v) in &self.env {
            parts.push(format!("{k}={}", sh_quote(v)));
        }
        parts.push(self.cli().to_string());
        parts.join(" ")
    }

    /// The same for PowerShell: `$env:X = $null` unsets, and an empty value unsets too
    /// (Windows has no empty variables). PowerShell has no `env`: the line keeps the
    /// variables it touches and puts them back when the agent ends, so the window's own
    /// `claude` and `codex` stay on the person's own account.
    pub fn powershell_command(&self) -> String {
        let mut names: Vec<&str> = self.unset();
        names.extend(self.env.iter().map(|(k, _)| *k));
        let mut set: Vec<String> = self
            .unset()
            .iter()
            .map(|v| format!("$env:{v} = $null"))
            .collect();
        for (k, v) in &self.env {
            if v.is_empty() {
                set.push(format!("$env:{k} = $null"));
            } else {
                set.push(format!("$env:{k} = {}", ps_quote(v)));
            }
        }
        set.push(self.cli().to_string());
        let list: Vec<String> = names.iter().map(|n| ps_quote(n)).collect();
        format!(
            "& {{ $keep = @{{}}; foreach ($n in {}) {{ $keep[$n] = [Environment]::GetEnvironmentVariable($n) }}; \
             try {{ {} }} finally {{ foreach ($n in $keep.Keys) {{ [Environment]::SetEnvironmentVariable($n, $keep[$n]) }} }} }}",
            list.join(","),
            set.join("; ")
        )
    }

    pub fn caveats(&self) -> Vec<String> {
        let mut out = vec![format!(
            "Keep the local proxy running (the Agent Relay app, or `relay serve`) while an app uses this account; {} answers 'connection refused' without it.",
            self.agent.name()
        )];
        match self.agent {
            Provider::Antigravity => out.push("In T3 Code add a separate Antigravity instance, keep its Google account mode, and give it these gateway environment variables. Its relay key supplies access.".into()),
            Provider::Claude => {
                out.push("Claude models only: the relay refuses other providers' models.".into());
                out.push("Needs no /login: the account's home has no login of its own, and the person's own ~/.claude stays as it is.".into());
            }
            Provider::Codex => {
                out.push("OpenAI models only: the relay refuses other providers' models.".into());
                out.push(
                    "Apps that run `codex app-server` (T3 Code and others) send their own client name. In a circle, set RELAY_CODEX_CLIENTS to that name on both computers and restart the circle. With a gateway, the relay admin must list it in the gateway's RELAY_CODEX_CLIENTS. Check with `relay account check codex --client-name '<name>'`; refused, Codex shows 403 \"This route only serves the Codex client\" and the gateway logs `client_unknown` with the name."
                        .into(),
                );
                out.push("Codex in a terminal (`codex`, `codex exec`) needs nothing extra.".into());
            }
        }
        out
    }

    pub fn to_json(&self, cli: Option<&Path>) -> Value {
        let env: serde_json::Map<String, Value> = self
            .env
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        let install = launch::INSTALL
            .iter()
            .find(|(a, _)| *a == self.cli())
            .map(|(_, h)| *h);
        json!({
            "agent": self.agent.as_str(),
            "name": self.label(),
            "home": self.home,
            "home_env": self.home_env(),
            "env": env,
            "unset": self.unset(),
            "cli": {"name": self.cli(), "path": cli, "install": install},
            "command": self.command(),
            "launcher": format!("relay {}", self.agent.as_str()),
            "caveats": self.caveats(),
        })
    }
}

/// Single-quotes `s` for a POSIX shell when it needs it.
pub fn sh_quote(s: &str) -> String {
    let plain = !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:@%+=,-".contains(&b));
    if plain {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Single-quotes `s` for PowerShell (a quote inside is doubled).
pub fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Where the proxy listens: `--port`, else the port it last used, else 47800.
pub fn proxy_port(paths: &Paths, port: Option<u16>) -> u16 {
    port.or_else(|| config::read_json::<config::Local>(&paths.local()).and_then(|l| l.port))
        .unwrap_or(config::SERVE_PORT)
}

/// Makes the relay homes, the local key and the Codex home's `base_url` current. Returns the
/// proxy's URL and key.
pub fn prepare(paths: &Paths, port: u16) -> Result<(String, String), String> {
    launch::ensure_profiles(paths, config::DEFAULT_MODEL)
        .map_err(|e| format!("Cannot create the relay profiles: {e}"))?;
    let local = config::local_settings(paths, false)
        .map_err(|e| format!("Cannot save the local key: {e}"))?;
    let url = format!("http://127.0.0.1:{port}");
    launch::codex_serve_profile(paths, &url)
        .map_err(|e| format!("Cannot write the Codex profile: {e}"))?;
    // The skill an agent reads to set the account up, current with this version.
    let _ = crate::skill::ensure(paths);
    Ok((url, local.local_key))
}

/// Is the desktop app on this computer?
pub fn app_installed() -> bool {
    if cfg!(target_os = "macos") {
        let home = config::home_dir();
        return Path::new("/Applications/Agent Relay.app").exists()
            || home.join("Applications/Agent Relay.app").exists();
    }
    if cfg!(windows) {
        // The installer's per-user folder, %LOCALAPPDATA%\Agent Relay.
        let installed = std::env::var_os("LOCALAPPDATA")
            .map(|d| PathBuf::from(d).join("Agent Relay").join("agent-relay.exe"));
        if installed.is_some_and(|p| p.is_file()) {
            return true;
        }
    }
    launch::which("agent-relay").is_some()
}

/// How to start the proxy, for the person or their agent.
pub fn start_json(port: u16) -> Value {
    let serve = if port == config::SERVE_PORT {
        "relay serve".to_string()
    } else {
        format!("relay serve --port {port}")
    };
    json!({
        "app_installed": app_installed(),
        "app": "Open the Agent Relay app and leave it running (it starts with the computer): it keeps the proxy on.",
        "command": serve,
        "background": background(port),
    })
}

/// `relay serve` started so it outlives the terminal: `nohup`, or on Windows PowerShell's
/// `Start-Process` with no window.
fn background(port: u16) -> String {
    let mut args = vec!["'serve'".to_string()];
    if port != config::SERVE_PORT {
        args.push(format!("'--port','{port}'"));
    }
    if cfg!(windows) {
        return format!(
            "Start-Process -WindowStyle Hidden relay -ArgumentList {}",
            args.join(",")
        );
    }
    let serve = if port == config::SERVE_PORT {
        "relay serve".to_string()
    } else {
        format!("relay serve --port {port}")
    };
    format!("nohup {serve} >/dev/null 2>&1 &")
}

/// `relay account --json`: this computer's relay, its proxy and the accounts for `agents`.
pub fn account_json(
    paths: &Paths,
    device: &config::Device,
    port: u16,
    url: &str,
    key: &str,
    probe: &Probe,
    agents: &[Provider],
) -> Value {
    let accounts: serde_json::Map<String, Value> = agents
        .iter()
        .map(|&a| {
            let cli = if a == Provider::Antigravity {
                "agy"
            } else {
                a.as_str()
            };
            let found = launch::which(cli);
            (
                a.as_str().to_string(),
                account(paths, a, url, key).to_json(found.as_deref()),
            )
        })
        .collect();
    let (detail, hint, _) = probe_hint(probe, port);
    let (person, gateway) = match probe {
        Probe::Ready {
            person, gateway, ..
        } if !person.is_empty() => (person.clone(), gateway.clone()),
        _ => (device.person.clone(), device.gateway.clone()),
    };
    let gateway = gateway.trim_end_matches('/').to_string();
    json!({
        "version": SCHEMA,
        "relay_version": config::version(),
        "home": paths.home,
        "joined": true,
        "gateway": gateway,
        "person": person,
        "device_id": device.device_id,
        "skill": crate::skill::dir(paths).join("SKILL.md"),
        "proxy": {
            "url": url,
            "port": port,
            "running": probe.running(),
            "state": probe.state(),
            "detail": (!detail.is_empty()).then_some(detail),
            "hint": (!hint.is_empty()).then_some(hint),
            "start": start_json(port),
        },
        "accounts": accounts,
    })
}

/// `relay account` for a person: the proxy's state and each account's settings, as
/// `relay serve` prints them.
pub fn account_text(v: &Value, accounts: &[Account]) -> String {
    let s = |x: &Value| x.as_str().unwrap_or("").to_string();
    let p = &v["proxy"];
    let state = if p["state"] == "ready" {
        "ready".to_string()
    } else {
        s(&p["detail"])
    };
    let mut out = format!(
        "Relay {} as {}. Local proxy {}: {state}\n",
        s(&v["gateway"]),
        s(&v["person"]),
        s(&p["url"]),
    );
    if let Some(h) = p["hint"].as_str() {
        out.push_str(&format!("  → {h}\n"));
    }
    for a in accounts {
        out.push_str(&format!("\n{}\n", a.label()));
        if !a.home_env().is_empty() {
            out.push_str(&format!("  home    {}\n", a.home.display()));
        }
        for (i, (k, x)) in a.env.iter().enumerate() {
            let lead = if i == 0 { "env     " } else { "        " };
            let shown = if x.is_empty() {
                "            (empty)"
            } else {
                x
            };
            out.push_str(&format!("  {lead}{k}={shown}\n"));
        }
        out.push_str(&format!("  shell   {}\n", a.command()));
        if a.agent == Provider::Codex {
            out.push_str("  Apps that run `codex app-server` send their own client name: relay account check codex --client-name '<name>'\n");
        }
    }
    out.push_str(&format!(
        "\nThe key only opens the proxy on this computer ({}/local.json). To let a coding agent set an app up: \"Read the skill at {} and follow it to set up Agent Relay as a separate account in <app>.\"\n",
        s(&v["home"]),
        s(&v["skill"])
    ));
    out
}

// --- Probing the proxy -------------------------------------------------------------------

/// What `GET /v1/whoami` on the proxy said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// Nothing listens on the port.
    NotRunning(String),
    /// The proxy holds another key: another app home, or a key replaced with `--new-key`.
    WrongKey,
    /// The gateway refused or removed the device; the reason.
    Refused(String),
    /// The proxy runs but cannot reach the gateway.
    Offline(String),
    /// Something else answered.
    Other(u16, String),
    Ready {
        person: String,
        device: String,
        gateway: String,
    },
}

impl Probe {
    pub fn state(&self) -> &'static str {
        match self {
            Probe::NotRunning(_) => "not_running",
            Probe::WrongKey => "wrong_key",
            Probe::Refused(_) => "refused",
            Probe::Offline(_) => "offline",
            Probe::Other(..) => "error",
            Probe::Ready { .. } => "ready",
        }
    }

    pub fn running(&self) -> bool {
        !matches!(self, Probe::NotRunning(_))
    }
}

/// The error message of a relay or provider error body.
fn message(body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let m = v["error"]["message"]
        .as_str()
        .or(v["message"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(body).chars().take(200).collect());
    m.chars().filter(|c| !c.is_control()).take(300).collect()
}

/// Reads a `GET /v1/whoami` answer.
pub fn classify_whoami(status: u16, body: &[u8]) -> Probe {
    let msg = message(body);
    match status {
        200 => {
            let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
            Probe::Ready {
                person: s("consumer"),
                device: s("device"),
                gateway: s("gateway"),
            }
        }
        401 if msg == "Unknown local key" => Probe::WrongKey,
        401 => Probe::Refused(msg),
        502 => Probe::Offline(msg),
        other => Probe::Other(other, msg),
    }
}

async fn local_call(
    url: &str,
    method: &str,
    path: &str,
    headers: Vec<(String, String)>,
    body: &'static [u8],
) -> Result<(u16, Vec<u8>), String> {
    let target = net::Target::parse(url)?;
    let go = async {
        let mut resp = net::request(&target, method, path, &headers, Bytes::from_static(body))
            .await
            .map_err(|e| e.to_string())?;
        let body = resp
            .read_limited(64 * 1024)
            .await
            .map_err(|e| e.to_string())?;
        Ok((resp.status, body))
    };
    tokio::time::timeout(Duration::from_secs(20), go)
        .await
        .unwrap_or_else(|_| Err("no answer in 20 seconds".into()))
}

/// Asks the proxy at `url` who it serves.
pub async fn probe(url: &str, key: &str) -> Probe {
    let headers = vec![("authorization".into(), format!("Bearer {key}"))];
    match local_call(url, "GET", "/v1/whoami", headers, b"").await {
        Ok((status, body)) => classify_whoami(status, &body),
        Err(e) => Probe::NotRunning(e),
    }
}

/// What the gateway said about a client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Client {
    Accepted,
    /// The client name is not one the gateway knows.
    Refused(String),
    /// The check could not be made; the reason.
    Unknown(u16, String),
}

/// Reads the answer to a check request. A gateway from before the check header runs its
/// usual checks on the empty body: a 400 (no model) means the client passed.
pub fn classify_client(status: u16, body: &[u8]) -> Client {
    let msg = message(body);
    match status {
        200 | 400 => Client::Accepted,
        403 if msg.contains("only serves") => Client::Refused(msg),
        other => Client::Unknown(other, msg),
    }
}

/// The client name a check uses for `agent`: `name` for Codex, else the CLI's own.
pub fn check_client_name(agent: Provider, name: Option<&str>) -> String {
    match (agent, name) {
        (Provider::Codex, Some(n)) => n.to_string(),
        (Provider::Codex, None) => "codex_exec".into(),
        (Provider::Claude, _) => "claude-cli".into(),
        (Provider::Antigravity, _) => "antigravity".into(),
    }
}

/// Asks the gateway, through the proxy, whether it accepts `agent` with client `name`.
pub async fn check_client(url: &str, key: &str, agent: Provider, name: &str) -> Client {
    let version = config::version();
    let mut headers = vec![
        ("authorization".to_string(), format!("Bearer {key}")),
        ("content-type".into(), "application/json".into()),
        (CHECK_HEADER.into(), "client".into()),
    ];
    let path = match agent {
        Provider::Antigravity => {
            headers.push(("user-agent".into(), format!("antigravity/cli/{version}")));
            "/antigravity/v1beta/models/gemini-3-flash:generateContent"
        }
        Provider::Codex => {
            headers.push(("originator".into(), name.to_string()));
            headers.push((
                "user-agent".into(),
                format!("{name}/{version} (relay account check)"),
            ));
            "/v1/responses"
        }
        Provider::Claude => {
            headers.push((
                "user-agent".into(),
                format!("claude-cli/{version} (external, relay account check)"),
            ));
            headers.push(("x-app".into(), "cli".into()));
            "/anthropic/v1/messages"
        }
    };
    match local_call(url, "POST", path, headers, b"{}").await {
        Ok((status, body)) => classify_client(status, &body),
        Err(e) => Client::Unknown(0, e),
    }
}

// --- relay account check -------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

/// One step of a check.
#[derive(Clone, Debug)]
pub struct Item {
    pub id: String,
    pub status: Status,
    pub detail: String,
    /// What to do, for a step that failed or warns.
    pub hint: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub items: Vec<Item>,
    /// The first failure's exit code, or 0.
    pub exit: u8,
    /// The line for the relay admin when the gateway refused a client name.
    pub admin_line: Option<String>,
}

impl Report {
    fn ok(&mut self, id: &str, detail: impl Into<String>) {
        self.push(id, Status::Ok, detail, None, exit::OK);
    }

    fn warn(&mut self, id: &str, detail: impl Into<String>, hint: impl Into<String>) {
        self.push(id, Status::Warn, detail, Some(hint.into()), exit::OK);
    }

    fn fail(&mut self, id: &str, detail: impl Into<String>, hint: impl Into<String>, code: u8) {
        self.push(id, Status::Fail, detail, Some(hint.into()), code);
    }

    fn push(
        &mut self,
        id: &str,
        status: Status,
        detail: impl Into<String>,
        hint: Option<String>,
        code: u8,
    ) {
        if self.exit == exit::OK {
            self.exit = code;
        }
        self.items.push(Item {
            id: id.into(),
            status,
            detail: detail.into(),
            hint,
        });
    }

    pub fn passed(&self) -> bool {
        self.exit == exit::OK
    }

    pub fn to_json(&self) -> Value {
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|i| {
                json!({
                    "id": i.id,
                    "status": match i.status { Status::Ok => "ok", Status::Warn => "warn", Status::Fail => "fail" },
                    "detail": i.detail,
                    "hint": i.hint,
                })
            })
            .collect();
        let failed = self
            .items
            .iter()
            .find(|i| i.status == Status::Fail)
            .map(|i| i.id.clone());
        json!({
            "version": SCHEMA,
            "ok": self.passed(),
            "exit": self.exit,
            "failed": failed,
            "checks": items,
            "admin_line": self.admin_line,
        })
    }

    /// For a person: one line a step, its hint under it.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for i in &self.items {
            let mark = match i.status {
                Status::Ok => "✓",
                Status::Warn => "!",
                Status::Fail => "✗",
            };
            out.push_str(&format!("{mark} {:<14} {}\n", i.id, i.detail));
            if let Some(h) = &i.hint {
                out.push_str(&format!("  → {h}\n"));
            }
        }
        out
    }
}

/// The hint for a proxy that did not answer as it should.
pub fn probe_hint(p: &Probe, port: u16) -> (String, String, u8) {
    let start = start_json(port);
    let serve = start["command"]
        .as_str()
        .unwrap_or("relay serve")
        .to_string();
    match p {
        Probe::NotRunning(e) => (
            format!("nothing answers on 127.0.0.1:{port} ({e})"),
            format!("Start the local proxy: open the Agent Relay app and leave it running, or run `{serve}` and keep it running."),
            exit::PROXY_OFF,
        ),
        Probe::WrongKey => (
            "the proxy on this port holds another local key".into(),
            format!("Another app home or an older key runs the proxy on port {port}. Quit it (the app, or the `relay serve` holding the port) and start it again, then run `relay account` again."),
            exit::PROXY_REFUSED,
        ),
        Probe::Refused(m) => (
            format!("the gateway refused this device: {m}"),
            "Ask your relay admin: the device was refused, removed or needs an update. Update the app from the gateway's /get/app, or join again with a new invite.".into(),
            exit::PROXY_REFUSED,
        ),
        Probe::Offline(m) => (
            format!("the proxy runs but {}", m.to_lowercase()),
            "Check this computer's network and that the gateway is up (open its address in a browser). The proxy reconnects by itself.".into(),
            exit::PROXY_REFUSED,
        ),
        Probe::Other(s, m) => (
            format!("unexpected answer {s}: {m}"),
            format!("Something other than Agent Relay may hold port {port}. Stop it, or start the relay on another port with `relay serve --port <port>` and run `relay account --port <port>`."),
            exit::PROXY_REFUSED,
        ),
        Probe::Ready { .. } => (String::new(), String::new(), exit::OK),
    }
}

/// `relay account check`: every step from this computer's setup to the gateway accepting
/// each agent's client, without a model call.
pub async fn check(
    paths: &Paths,
    port: Option<u16>,
    agents: &[Provider],
    client_name: Option<&str>,
) -> Report {
    let mut r = Report::default();
    let device = match crate::circle::device(paths) {
        Ok(d) => d,
        Err(e) => {
            r.fail(
                "joined",
                e,
                "Ask your relay admin for an invite link, install the Agent Relay app from the gateway's /get/app page, and open the link (or run `relay join '<invite link>'`).",
                exit::NOT_SET_UP,
            );
            return r;
        }
    };
    r.ok("joined", format!("{} as {}", device.gateway, device.person));
    if !device.uses() {
        r.fail(
            "uses",
            "this computer only shares; its invite does not use the pool",
            "Ask your relay admin for an invite that uses the pool, then join again with it (`relay join --force '<invite link>'`).",
            exit::NOT_SET_UP,
        );
        return r;
    }
    let port = proxy_port(paths, port);
    let (url, key) = match prepare(paths, port) {
        Ok(p) => p,
        Err(e) => {
            r.fail(
                "profiles",
                e,
                format!("Check that {} is writable.", paths.home.display()),
                exit::ERROR,
            );
            return r;
        }
    };
    r.ok(
        "profiles",
        format!("relay homes in {}", paths.home.display()),
    );
    let p = probe(&url, &key).await;
    if let Probe::Ready { person, .. } = &p {
        r.ok("proxy", format!("{url} answers with this computer's key"));
        if device.gateway == "circle" {
            r.ok(
                "circle",
                "Local circle proxy is running. Check relay circle peers for availability.",
            );
        } else {
            r.ok("gateway", format!("connected, using the pool as {person}"));
        }
    } else {
        let (detail, hint, code) = probe_hint(&p, port);
        let id = if p.running() { "gateway" } else { "proxy" };
        if p.running() {
            r.ok("proxy", format!("{url} is running"));
        }
        let id = if p == Probe::WrongKey { "key" } else { id };
        r.fail(id, detail, hint, code);
        return r;
    }
    for &agent in agents {
        let a = if agent == Provider::Antigravity {
            "agy"
        } else {
            agent.as_str()
        };
        match launch::which(a) {
            Some(found) => r.ok(&format!("cli:{a}"), found.display().to_string()),
            None => {
                let how = launch::INSTALL
                    .iter()
                    .find(|(n, _)| *n == a)
                    .map(|(_, h)| *h)
                    .unwrap_or("");
                r.warn(
                    &format!("cli:{a}"),
                    format!("{a} is not on this PATH"),
                    format!(
                        "Apps that bring their own {} do not need it; otherwise install it: {how}",
                        agent.name()
                    ),
                );
            }
        }
        let name = check_client_name(agent, client_name);
        let id = format!("client:{a}");
        match check_client(&url, &key, agent, &name).await {
            Client::Accepted if device.gateway == "circle" => {
                r.ok(&id, format!("the local circle policy accepts {name}"))
            }
            Client::Accepted => r.ok(
                &id,
                match agent {
                    Provider::Codex if client_name.is_none() => format!("the gateway accepts Codex as \"{name}\" (the CLI); for an app, add --client-name '<name>'"),
                    Provider::Codex => format!("the gateway accepts Codex as \"{name}\""),
                    Provider::Claude => "the gateway accepts Claude Code".to_string(),
                    Provider::Antigravity => "the gateway accepts Antigravity".to_string(),
                },
            ),
            Client::Refused(_) if device.gateway == "circle" => r.fail(
                &id,
                format!("the local circle policy refuses {} client \"{name}\"", agent.name()),
                if agent == Provider::Codex {
                    format!("Set RELAY_CODEX_CLIENTS={name} on both computers and restart the circle.")
                } else {
                    format!("Use the official {} client.", agent.name())
                },
                exit::CLIENT_REFUSED,
            ),
            Client::Refused(msg) => {
                if agent == Provider::Codex {
                    let line = format!("RELAY_CODEX_CLIENTS={name}");
                    r.fail(
                        &id,
                        format!("the gateway refuses Codex client name \"{name}\""),
                        format!("Send your relay admin this line to add to the gateway's settings (next to any names already there, comma-separated), then restart the gateway: {line}"),
                        exit::CLIENT_REFUSED,
                    );
                    r.admin_line = Some(line);
                } else {
                    r.fail(
                        &id,
                        format!("the gateway refuses {} client: {msg}", agent.name()),
                        "Update the Agent Relay app or gateway and run `relay account check` again.",
                        exit::CLIENT_REFUSED,
                    );
                }
            }
            Client::Unknown(status, m) => r.fail(
                &id,
                format!("the check got {status}: {m}"),
                "Run `relay account check` again; if it repeats, run `relay send-logs` and tell your relay admin.",
                exit::PROXY_REFUSED,
            ),
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(dir: &Path) -> Paths {
        Paths {
            home: dir.join("relay"),
        }
    }

    #[test]
    fn accounts_carry_home_env_and_a_command() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        let claude = account(
            &p,
            Provider::Claude,
            "http://127.0.0.1:47800",
            "relay-local-k",
        );
        let v = claude.to_json(None);
        assert_eq!(v["name"], "Claude (relay)");
        assert_eq!(v["home_env"], "CLAUDE_CONFIG_DIR");
        assert_eq!(v["env"]["CLAUDE_CONFIG_DIR"], json!(p.claude()));
        assert_eq!(
            v["env"]["ANTHROPIC_BASE_URL"],
            "http://127.0.0.1:47800/anthropic"
        );
        assert_eq!(v["env"]["ANTHROPIC_AUTH_TOKEN"], "relay-local-k");
        assert_eq!(v["env"]["ANTHROPIC_API_KEY"], "");
        assert_eq!(v["env"]["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1");
        assert_eq!(v["cli"]["path"], Value::Null);
        assert!(v["unset"]
            .as_array()
            .unwrap()
            .contains(&json!("CLAUDE_CODE_OAUTH_TOKEN")));
        let cmd = claude.command();
        if cfg!(windows) {
            assert_eq!(cmd, claude.powershell_command());
        } else {
            assert!(cmd.starts_with("env -u CLAUDE_CODE_OAUTH_TOKEN"), "{cmd}");
            assert!(cmd.contains(" ANTHROPIC_API_KEY='' "), "{cmd}");
            assert!(cmd.ends_with(" claude"), "{cmd}");
        }
        // Windows: the same account as a PowerShell line.
        let ps = claude.powershell_command();
        assert!(
            ps.starts_with("& { $keep = @{}; foreach ($n in 'CLAUDE_CODE_OAUTH_TOKEN',"),
            "{ps}"
        );
        assert!(
            ps.contains("try { $env:CLAUDE_CODE_OAUTH_TOKEN = $null; "),
            "{ps}"
        );
        assert!(ps.contains("; $env:ANTHROPIC_API_KEY = $null; "), "{ps}");
        assert!(
            ps.contains("; $env:ANTHROPIC_AUTH_TOKEN = 'relay-local-k'; "),
            "{ps}"
        );
        assert!(ps.contains("'ANTHROPIC_AUTH_TOKEN'"), "{ps}");
        assert!(
            ps.ends_with("; claude } finally { foreach ($n in $keep.Keys) { [Environment]::SetEnvironmentVariable($n, $keep[$n]) } } }"),
            "{ps}"
        );

        let codex = account(
            &p,
            Provider::Codex,
            "http://127.0.0.1:47800",
            "relay-local-k",
        );
        let v = codex.to_json(Some(Path::new("/usr/bin/codex")));
        assert_eq!(v["name"], "Codex (relay)");
        assert_eq!(v["env"]["CODEX_HOME"], json!(p.codex_serve()));
        assert_eq!(v["env"]["AGENT_RELAY_KEY"], "relay-local-k");
        assert_eq!(v["cli"]["path"], "/usr/bin/codex");
        assert!(v["caveats"].to_string().contains("RELAY_CODEX_CLIENTS"));
        assert!(!v["unset"]
            .as_array()
            .unwrap()
            .contains(&json!("CODEX_HOME")));
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(
            sh_quote("/home/a/.config/agent-relay/claude"),
            "/home/a/.config/agent-relay/claude"
        );
        assert_eq!(sh_quote(""), "''");
        assert_eq!(
            sh_quote("/Users/a/Library/Application Support/Agent Relay/claude"),
            "'/Users/a/Library/Application Support/Agent Relay/claude'"
        );
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(
            ps_quote(r"C:\Users\Sam O'Neil\AppData\Roaming\Agent Relay\claude"),
            r"'C:\Users\Sam O''Neil\AppData\Roaming\Agent Relay\claude'"
        );
    }

    #[test]
    fn relay_serve_in_the_background() {
        let bg = background(config::SERVE_PORT);
        let other = background(47811);
        if cfg!(windows) {
            assert_eq!(
                bg,
                "Start-Process -WindowStyle Hidden relay -ArgumentList 'serve'"
            );
            assert!(
                other.ends_with("-ArgumentList 'serve','--port','47811'"),
                "{other}"
            );
        } else {
            assert_eq!(bg, "nohup relay serve >/dev/null 2>&1 &");
            assert_eq!(other, "nohup relay serve --port 47811 >/dev/null 2>&1 &");
        }
    }

    #[test]
    fn prepare_makes_the_profiles_and_keeps_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        let (url, key) = prepare(&p, 47811).unwrap();
        assert_eq!(url, "http://127.0.0.1:47811");
        assert!(key.starts_with("relay-local-"));
        assert!(p.claude().join(".claude.json").exists());
        assert!(p.codex().join("config.toml").exists());
        let toml = std::fs::read_to_string(p.codex_serve().join("config.toml")).unwrap();
        assert!(
            toml.contains("base_url = \"http://127.0.0.1:47811/v1\""),
            "{toml}"
        );
        // The same key next time; the port a running proxy recorded wins over the default.
        let (_, again) = prepare(&p, 47811).unwrap();
        assert_eq!(again, key);
        assert_eq!(proxy_port(&p, None), config::SERVE_PORT);
        config::save_local_port(&p, 47822).unwrap();
        assert_eq!(proxy_port(&p, None), 47822);
        assert_eq!(proxy_port(&p, Some(1234)), 1234);
        let local: config::Local = config::read_json(&p.local()).unwrap();
        assert_eq!(local.local_key, key, "recording the port keeps the key");
    }

    #[test]
    fn answers_map_to_states() {
        let ready = classify_whoami(
            200,
            br#"{"consumer":"riya","device":"dev_1","gateway":"https://g"}"#,
        );
        assert_eq!(ready.state(), "ready");
        let wrong =
            br#"{"type":"error","error":{"message":"Unknown local key","type":"relay_error"}}"#;
        assert_eq!(classify_whoami(401, wrong), Probe::WrongKey);
        let gone = br#"{"error":{"message":"This device was removed from the relay."}}"#;
        assert_eq!(classify_whoami(401, gone).state(), "refused");
        assert_eq!(classify_whoami(502, b"{}").state(), "offline");
        assert_eq!(classify_whoami(404, b"nope").state(), "error");
        assert!(!Probe::NotRunning("refused".into()).running());

        assert_eq!(classify_client(200, br#"{"ok":true}"#), Client::Accepted);
        assert_eq!(
            classify_client(400, b"{}"),
            Client::Accepted,
            "older gateways"
        );
        let refused = br#"{"error":{"message":"This route only serves the Codex client."}}"#;
        assert!(matches!(classify_client(403, refused), Client::Refused(_)));
        let not_user = br#"{"error":{"message":"This device does not use the pool."}}"#;
        assert!(matches!(
            classify_client(403, not_user),
            Client::Unknown(403, _)
        ));
        assert_eq!(
            check_client_name(Provider::Codex, Some("T3 Code")),
            "T3 Code"
        );
        assert_eq!(check_client_name(Provider::Codex, None), "codex_exec");
        assert_eq!(
            check_client_name(Provider::Claude, Some("T3 Code")),
            "claude-cli"
        );
    }

    #[test]
    fn every_failure_has_a_hint_and_an_exit_code() {
        for p in [
            Probe::NotRunning("connection refused".into()),
            Probe::WrongKey,
            Probe::Refused("This device was removed from the relay.".into()),
            Probe::Offline("Cannot reach the relay gateway".into()),
            Probe::Other(404, "x".into()),
        ] {
            let (detail, hint, code) = probe_hint(&p, 47800);
            assert!(!detail.is_empty() && !hint.is_empty(), "{p:?}");
            assert_ne!(code, exit::OK, "{p:?}");
        }
        assert_eq!(
            probe_hint(&Probe::NotRunning(String::new()), 47800).2,
            exit::PROXY_OFF
        );
        assert!(probe_hint(&Probe::NotRunning(String::new()), 47801)
            .1
            .contains("relay serve --port 47801"));
    }

    #[tokio::test]
    async fn check_stops_at_the_first_missing_step() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        let r = check(&p, Some(9), &[Provider::Claude], None).await;
        assert_eq!(r.exit, exit::NOT_SET_UP);
        let v = r.to_json();
        assert_eq!(v["version"], SCHEMA);
        assert_eq!(v["ok"], false);
        assert_eq!(v["failed"], "joined");
        assert!(v["checks"][0]["hint"]
            .as_str()
            .unwrap()
            .contains("relay join"));
        assert!(r.text().contains("✗ joined"));

        // Joined, nothing on the port: the proxy step fails with how to start it.
        let device = config::Device {
            gateway: "https://relay.example".into(),
            device_id: "dev_test".into(),
            person: "riya".into(),
            roles: vec![protocol::messages::Role::Uses],
            own_donor: None,
        };
        config::write_json(&p.device(), &device).unwrap();
        config::save_key(&p.key(), &protocol::DeviceKey::generate()).unwrap();
        if config::key_in_keychain() {
            return; // macOS keeps keys in the keychain; the rest needs a file key
        }
        let free = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let r = check(&p, Some(free), &[Provider::Codex], Some("T3 Code")).await;
        let v = r.to_json();
        assert_eq!(r.exit, exit::PROXY_OFF, "{v}");
        assert_eq!(v["failed"], "proxy");
        assert!(
            v["checks"].to_string().contains("relay serve --port"),
            "{v}"
        );
    }
}
