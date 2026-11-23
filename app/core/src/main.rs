//! `relay`: the headless Agent Relay app.
//!
//! ```text
//! relay join <invite link> [--name NAME] [--force]
//! relay share [--slots N] [--stop-at PCT] [--serve [--port P]] [--panel-port P | --no-panel]
//! relay serve [--port P] [--new-key] [--share ...]
//! relay codex [codex arguments]      relay claude [claude arguments]
//! relay status [--json]
//! relay owner [pause|resume <codex|claude>]
//! ```
//!
//! One process may share and serve at once, over one socket.

use relay_core::config::{self, Paths};
use relay_core::donor::{Donor, Logins, Settings};
use relay_core::link::Link;
use relay_core::proxy::{self, Proxy};
use relay_core::{join, launch, panel, refresh, say, usage};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

const HELP: &str = "relay: use or share Codex and Claude Code through an Agent Relay gateway.

  relay join <invite link> [--name NAME] [--force]
                       join the relay with the link the admin sent
  relay share [--slots N] [--stop-at PCT] [--serve [--port P]] [--panel-port P | --no-panel]
                       share this device's logins with the pool
  relay serve [--port P] [--new-key] [--share]
                       keep the local proxy running for apps that start the CLI themselves
  relay codex [args]   start Codex through the relay (arguments pass through)
  relay claude [args]  start Claude Code through the relay
  relay status [--json]
  relay owner [pause|resume <codex|claude>]

Files live in $RELAY_APP_HOME (default ~/.config/agent-relay).";

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("{msg}");
    ExitCode::from(1)
}

/// Simple flags: `--name value`, `--flag`.
struct Args {
    rest: Vec<String>,
}

impl Args {
    fn flag(&mut self, name: &str) -> bool {
        match self.rest.iter().position(|a| a == name) {
            Some(i) => {
                self.rest.remove(i);
                true
            }
            None => false,
        }
    }

    fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        let eq = format!("{name}=");
        if let Some(i) = self.rest.iter().position(|a| a.starts_with(&eq)) {
            let v = self.rest.remove(i)[eq.len()..].to_string();
            return Ok(Some(v));
        }
        match self.rest.iter().position(|a| a == name) {
            Some(i) if i + 1 < self.rest.len() => {
                self.rest.remove(i);
                Ok(Some(self.rest.remove(i)))
            }
            Some(_) => Err(format!("{name} needs a value")),
            None => Ok(None),
        }
    }

    fn parsed<T: std::str::FromStr>(&mut self, name: &str) -> Result<Option<T>, String> {
        match self.value(name)? {
            Some(v) => v
                .parse()
                .map(Some)
                .map_err(|_| format!("{name}: not a valid value: {v}")),
            None => Ok(None),
        }
    }

    fn done(&self) -> Result<(), String> {
        match self.rest.first() {
            Some(a) => Err(format!("unknown argument: {a}\n\n{HELP}")),
            None => Ok(()),
        }
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = argv.first().cloned() else {
        println!("{HELP}");
        return ExitCode::from(2);
    };
    let rest = argv[1..].to_vec();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail(e),
    };
    let paths = Paths::from_env();
    rt.block_on(async move {
        match command.as_str() {
            // Everything after the agent name goes to the agent untouched, flags included.
            "codex" | "run" => run_agent("codex", rest, &paths).await,
            "claude" => run_agent("claude", rest, &paths).await,
            "join" => cmd_join(Args { rest }, &paths).await,
            "share" => cmd_share(Args { rest }, &paths, true).await,
            "serve" => cmd_share(Args { rest }, &paths, false).await,
            "status" => cmd_status(Args { rest }, &paths).await,
            "owner" => cmd_owner(rest, &paths),
            "version" | "--version" | "-V" => {
                println!("relay {}", config::version());
                ExitCode::SUCCESS
            }
            "help" | "--help" | "-h" => {
                println!("{HELP}");
                ExitCode::SUCCESS
            }
            other => fail(format!("unknown command: {other}\n\n{HELP}")),
        }
    })
}

async fn cmd_join(mut args: Args, paths: &Paths) -> ExitCode {
    let parsed = (|| {
        let name = args.value("--name")?.unwrap_or_else(config::host_name);
        let model = args
            .value("--model")?
            .unwrap_or_else(|| config::DEFAULT_MODEL.to_string());
        let force = args.flag("--force");
        let link = if args.rest.is_empty() {
            return Err(format!("relay join needs the invite link.\n\n{HELP}"));
        } else {
            args.rest.remove(0)
        };
        args.done()?;
        Ok((name, model, force, link))
    })();
    let (name, model, force, link) = match parsed {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    if paths.device().exists() && !force {
        return fail(format!(
            "This device already joined a relay ({}). Add --force to join again with a new invite.",
            paths.home.display()
        ));
    }
    let device = match join::join(paths, &link, &name).await {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    if device.uses() {
        if let Err(e) = launch::ensure_profiles(paths, &model) {
            return fail(format!("Cannot create the relay profiles: {e}"));
        }
    }
    println!(
        "Joined {} as \"{}\" ({}). Device {}.",
        device.gateway,
        device.person,
        roles(&device.roles),
        device.device_id
    );
    println!(
        "The device key is in {} and never leaves this device.",
        paths.key().display()
    );
    if device.uses() {
        println!("Your own ~/.codex and ~/.claude logins and settings are untouched.");
        println!("Start an agent through the relay with:\n  relay codex\n  relay claude");
    }
    if device.shares() {
        println!("Share this device's logins with:\n  relay share");
    }
    ExitCode::SUCCESS
}

fn roles(roles: &[protocol::messages::Role]) -> String {
    let names: Vec<&str> = roles
        .iter()
        .map(|r| match r {
            protocol::messages::Role::Shares => "shares",
            protocol::messages::Role::Uses => "uses the pool",
        })
        .collect();
    names.join(" and ")
}

/// `relay share` and `relay serve`: one process, one socket, either or both.
async fn cmd_share(mut args: Args, paths: &Paths, share_first: bool) -> ExitCode {
    let parsed = (|| -> Result<_, String> {
        let share = share_first || args.flag("--share");
        let serve = !share_first || args.flag("--serve");
        let slots: u32 = args
            .parsed("--slots")?
            .or(args.parsed("--concurrency")?)
            .unwrap_or(2);
        let stop_at: f64 = args.parsed("--stop-at")?.unwrap_or(100.0);
        let port: u16 = args.parsed("--port")?.unwrap_or(config::SERVE_PORT);
        let panel_port: u16 = args.parsed("--panel-port")?.unwrap_or(config::PANEL_PORT);
        let no_panel = args.flag("--no-panel");
        let new_key = args.flag("--new-key");
        args.done()?;
        Ok((
            share,
            serve,
            slots.clamp(1, protocol::messages::MAX_SLOTS),
            stop_at,
            port,
            (!no_panel).then_some(panel_port),
            new_key,
        ))
    })();
    let (share, serve, slots, stop_at, port, panel_port, new_key) = match parsed {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let (device, key) = match config::load(paths) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    if share && !device.shares() {
        return fail(
            "This device was not invited to share. Ask the admin for an invite that shares.",
        );
    }
    if serve && !device.uses() {
        return fail(
            "This device was not invited to use the pool. Ask the admin for an invite that does.",
        );
    }

    let donor = if share {
        let logins = Logins::from_env();
        let mut found = Vec::new();
        for p in provider::Provider::ALL {
            match logins.read(p) {
                Ok(_) => {
                    println!("  {} login on this device: found", p.name());
                    found.push(p);
                }
                Err(e) => println!("  {} login on this device: missing ({e})", p.name()),
            }
        }
        if found.is_empty() {
            return fail(
                "No Codex or Claude Code login on this device. Sign in to at least one first.",
            );
        }
        let names: Vec<&str> = found.iter().map(|p| p.name()).collect();
        let donor = match Donor::new(
            paths.clone(),
            device.gateway.clone(),
            logins,
            Settings { slots, stop_at },
        ) {
            Ok(d) => Arc::new(d),
            Err(e) => return fail(e),
        };
        say(&format!(
            "● sharing {} through {}  ({slots} slots{})",
            names.join(" + "),
            device.gateway,
            if stop_at < 100.0 {
                format!(", stops at {stop_at:.0}% weekly usage")
            } else {
                String::new()
            }
        ));
        Some(donor)
    } else {
        None
    };

    let link = match Link::new(device.clone(), key, donor.clone()) {
        Ok(l) => Arc::new(l),
        Err(e) => return fail(e),
    };

    if let Some(donor) = &donor {
        tokio::spawn(refresh::watch(donor.clone()));
        let d = donor.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                d.reload_owner();
            }
        });
        if let Some(pp) = panel_port {
            match tokio::net::TcpListener::bind(("127.0.0.1", pp)).await {
                Ok(l) => {
                    say(&format!(
                        "● control this device at http://127.0.0.1:{pp}/#{}",
                        donor.panel_key()
                    ));
                    tokio::spawn(panel::serve(l, donor.clone(), pp));
                }
                Err(e) => say(&format!("! owner page not started: port {pp}: {e}")),
            }
        }
    }

    if serve {
        let mut local: config::Local = config::read_json(&paths.local()).unwrap_or_default();
        if new_key || !local.local_key.starts_with("relay-local-") {
            local.local_key = config::new_local_key();
            if let Err(e) = config::write_json(&paths.local(), &local) {
                return fail(format!("Cannot save the local key: {e}"));
            }
        }
        let listener = match proxy::bind(port).await {
            Ok(l) => l,
            Err(e) => {
                return fail(format!(
                    "Cannot listen on 127.0.0.1:{port} ({e}). Is serve already running? Choose another port with --port."
                ))
            }
        };
        let url = format!("http://127.0.0.1:{port}");
        let _ = launch::ensure_profiles(paths, config::DEFAULT_MODEL);
        if let Err(e) = launch::codex_serve_profile(paths, &url) {
            return fail(format!("Cannot write the Codex profile: {e}"));
        }
        let k = &local.local_key;
        println!(
            "Local proxy on {url} for gateway {}. Apps lose the relay while it is stopped.\n",
            device.gateway
        );
        println!("Claude Code account");
        println!("  home    {}", paths.claude().display());
        println!("  env     ANTHROPIC_BASE_URL={url}/anthropic");
        println!("          ANTHROPIC_AUTH_TOKEN={k}");
        println!("          ANTHROPIC_API_KEY=            (empty)");
        println!("          CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1\n");
        println!("Codex account");
        println!("  home    {}", paths.codex_serve().display());
        println!("  env     {}={k}", config::TOKEN_ENV);
        println!("  The gateway must list the app's Codex client name in RELAY_CODEX_CLIENTS, for example \"T3 Code\".\n");
        println!("The key is kept in {}, so these settings survive a restart. Replace it with --new-key.", paths.local().display());
        let proxy = Arc::new(Proxy {
            link: link.clone(),
            key: local.local_key.clone(),
            paths: paths.clone(),
        });
        tokio::spawn(async move {
            let _ = proxy::serve(listener, proxy).await;
        });
    }

    let runner = tokio::spawn(link.clone().run());
    tokio::select! {
        fatal = runner => {
            if let Ok(f) = fatal {
                eprintln!("{}", f.message());
            }
            if !serve {
                return ExitCode::from(2);
            }
            // Apps keep their settings pointed at the proxy: it stays up and answers 401
            // with the reason, rather than vanishing.
            let _ = tokio::signal::ctrl_c().await;
            ExitCode::from(2)
        }
        _ = tokio::signal::ctrl_c() => {
            say("■ stopped");
            ExitCode::SUCCESS
        }
    }
}

async fn run_agent(agent: &str, extra: Vec<String>, paths: &Paths) -> ExitCode {
    let Some(found) = launch::which(agent) else {
        let how = launch::INSTALL
            .iter()
            .find(|(a, _)| *a == agent)
            .map(|(_, h)| *h)
            .unwrap_or("");
        return fail(format!("{agent} CLI not found. Install it with: {how}"));
    };
    let (device, key) = match config::load(paths) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    if !device.uses() {
        return fail(
            "This device was not invited to use the pool. Ask the admin for an invite that does.",
        );
    }
    if let Err(e) = launch::ensure_profiles(paths, config::DEFAULT_MODEL) {
        return fail(format!("Cannot create the relay profiles: {e}"));
    }
    std::env::set_var("RELAY_QUIET", "1");
    let link = match Link::new(device, key, None) {
        Ok(l) => Arc::new(l),
        Err(e) => return fail(e),
    };
    tokio::spawn(link.clone().run());
    let listener = match proxy::bind(0).await {
        Ok(l) => l,
        Err(e) => return fail(format!("Cannot start the local proxy: {e}")),
    };
    let local = match listener.local_addr() {
        Ok(a) => format!("http://127.0.0.1:{}", a.port()),
        Err(e) => return fail(e),
    };
    let local_key = config::new_local_key();
    let proxy = Arc::new(Proxy {
        link: link.clone(),
        key: local_key.clone(),
        paths: paths.clone(),
    });
    tokio::spawn(async move {
        let _ = proxy::serve(listener, proxy).await;
    });
    let mut child =
        match launch::agent_command(agent, &found, paths, &local, &local_key, &extra).spawn() {
            Ok(c) => c,
            Err(e) => return fail(format!("Cannot start {agent}: {e}")),
        };
    // The proxy lives in this process, so stay alive for the agent. Ctrl-C belongs to the agent.
    tokio::spawn(async {
        loop {
            if tokio::signal::ctrl_c().await.is_err() {
                break;
            }
        }
    });
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        tokio::spawn(async move {
            use tokio::signal::unix::{signal, SignalKind};
            if let Ok(mut term) = signal(SignalKind::terminate()) {
                term.recv().await;
                let _ = std::process::Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status();
            }
        });
    }
    match child.wait().await {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8),
        Err(e) => fail(e),
    }
}

async fn cmd_status(mut args: Args, paths: &Paths) -> ExitCode {
    let as_json = args.flag("--json");
    if let Err(e) = args.done() {
        return fail(e);
    }
    let (device, key) = match config::load(paths) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    std::env::set_var("RELAY_QUIET", "1");
    let link = match Link::new(device.clone(), key, None) {
        Ok(l) => Arc::new(l),
        Err(e) => return fail(e),
    };
    let runner = tokio::spawn(link.clone().run());
    let up = link.wait_up(Duration::from_secs(10)).await;
    let welcome = link.welcome();
    let fatal = link.fatal();
    runner.abort();
    let store = usage::load(paths);
    let owner: serde_json::Value =
        config::read_json(&paths.owner()).unwrap_or(serde_json::Value::Null);
    let owner = policy::clean_owner(&owner).to_json();
    if as_json {
        let out = serde_json::json!({
            "home": paths.home, "gateway": device.gateway, "device_id": device.device_id,
            "person": welcome.as_ref().map(|w| w.person.clone()).unwrap_or(device.person.clone()),
            "roles": welcome.as_ref().map(|w| w.roles.clone()).unwrap_or(device.roles.clone()),
            "connected": up, "refused": fatal.as_ref().map(|f| f.message()),
            "warning": welcome.and_then(|w| w.warning), "owner": owner, "usage": store,
        });
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    } else {
        let state = match (&fatal, up) {
            (Some(f), _) => f.message(),
            (None, true) => "connected".into(),
            (None, false) => "cannot reach the gateway".into(),
        };
        println!("Home     {}", paths.home.display());
        println!("Gateway  {}", device.gateway);
        println!("Device   {}", device.device_id);
        println!("Person   {} ({})", device.person, roles(&device.roles));
        println!("State    {state}");
        if let Some(w) = welcome.and_then(|w| w.warning) {
            println!("Warning  {w}");
        }
        for (p, t) in &store.totals {
            println!(
                "Used     {p}: {} requests, {} input ({} cached), {} output tokens",
                t.requests, t.input, t.cached, t.output
            );
        }
    }
    if fatal.is_some() {
        ExitCode::from(2)
    } else if up {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(3)
    }
}

/// `relay owner`: the owner's settings from the command line. A running `relay share`
/// picks them up within a second.
fn cmd_owner(rest: Vec<String>, paths: &Paths) -> ExitCode {
    let data: serde_json::Value =
        config::read_json(&paths.owner()).unwrap_or(serde_json::json!({}));
    let mut owner = policy::clean_owner(&data);
    match rest
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["show"] => {}
        [verb @ ("pause" | "resume"), agent] => {
            let Some(p) = provider::Provider::parse(agent) else {
                return fail("The agent is codex or claude.");
            };
            owner.paused.retain(|x| *x != p);
            if *verb == "pause" {
                owner.paused.push(p);
                owner.paused.sort_by_key(|p| p.as_str());
            }
            let mut saved = owner.to_json();
            if let Some(k) = data.get("key") {
                saved["key"] = k.clone();
            }
            if let Err(e) = config::write_json(&paths.owner(), &saved) {
                return fail(e);
            }
        }
        _ => {
            return fail(format!(
                "usage: relay owner [pause|resume <codex|claude>]\n\n{HELP}"
            ))
        }
    }
    println!("{}", owner.to_json());
    ExitCode::SUCCESS
}
