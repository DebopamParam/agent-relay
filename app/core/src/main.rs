//! `relay`: the headless Agent Relay app.
//!
//! ```text
//! relay join <invite link> [--name NAME] [--force]
//! relay web [install | url | status | uninstall] [--port P] [--new-key] [--start]
//! relay share [--slots N] [--stop-at PCT] [--serve [--port P]] [--panel-port P | --no-panel]
//! relay serve [--port P] [--new-key] [--share ...]
//! relay codex [codex arguments]      relay claude [claude arguments]
//! relay status [--json]
//! relay pool [--json]
//! relay account [claude|codex|antigravity] [--json] [--port P]
//! relay account check [claude|codex|antigravity] [--client-name NAME] [--json] [--port P]
//! relay skill path | print
//! relay owner [pause|resume <codex|claude|antigravity>]
//! relay circle create | join | preview | start | invite | peers | approve | limits | revoke | name
//! relay circle policy show | set | apply
//! relay circle admin show | add | remove | transfer | claim | pin
//! relay circle list | pause | resume | stop | clear-invites | leave
//! ```
//!
//! One process may share and serve at once, over one socket.

use relay_core::account::{self, exit};
use relay_core::circle;
use relay_core::config::{self, Paths};
use relay_core::donor::Logins;
use relay_core::link::Link;
use relay_core::proxy::{self, Proxy};
use relay_core::session::{self, Session};
use relay_core::{join, launch, say, usage};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

const HELP: &str = "relay: use or share Codex, Claude Code and Antigravity through a gateway or a private circle.

  relay circle list                                 list saved private circles
  relay circle create <name> [--new] | join [code] [--new]  omit the code to paste privately
  relay circle start [--circle ID] [--port P] [--new-key]   run the circle and local proxy (also relay serve)
  relay circle invite | peers [--circle ID]         pair one friend or compare four words
                       add --json to any circle command for machine-readable output
  relay circle preview [code]                       read an invite before joining; changes nothing
  relay circle approve <id> --phrase 'four words here' [--label NAME] [--share] [--receive]
                       --share lets them spend quota, --receive lets them see prompts
                       optional per-friend token caps: all of --5h N --week N --slots N
  relay circle limits --providers codex,claude,antigravity --5h N --week N --slots N
                       select authorized providers and total token caps, or --providers none
  relay circle revoke <id>
  relay circle name <name> [--circle ID]            set or update your display name (up to 40 chars; alias: my_name)
  relay circle policy show | set | apply            the welcome and recommended caps of the admins
                       set (admins): [--welcome TEXT] [--pool-5h N --pool-week N]
                         [--member-5h N --member-week N] [--providers codex,claude,antigravity | none]
                         [--invites anyone|admins]
                       apply: [--pool] [--member] copies the caps into your own limits; add --yes
                         to raise one. It never turns sharing on.
  relay circle admin show | add <id> | remove <id> | transfer <id> --confirm
                       up to three co-admins; a transfer cannot be undone. In a circle from
                       before 0.2.6: claim offers yourself, pin <id> trusts that person
                       create and join take --my-name NAME (up to 40 chars; shown to mutually
                       approved friends, and for founders also on invite previews); join also
                       takes --use-pool-cap, --use-member-cap and --allow-non-admin
  relay circle leave | stop | pause | resume | clear-invites [--circle ID]
                       leave deletes local circle membership (active budget ledger kept)

  relay use gateway [ID] | circle [ID] | pause      switch which saved workspace is active (one at a time)
  relay join <invite link> [--name NAME] [--force]
                       join the relay with the link the admin sent
  relay leave          leave the joined gateway and clear local device credentials
  relay web [install | url | status | uninstall] [--port P] [--new-key] [--start]
                       run the full Agent Relay web app on loopback (default port 47900),
                       or install it as a 24/7 systemd user service for SSH port forwarding
  relay share [--slots N] [--stop-at PCT] [--serve [--port P]] [--panel-port P | --no-panel]
                       share this device's logins with the pool
  relay serve [--port P] [--new-key] [--share]
                       keep the local proxy running for apps that start the CLI themselves
                       (with a circle this runs relay circle start; share with relay circle limits)
  relay codex [args]   start Codex through the relay (arguments pass through)
  relay claude [args]  start Claude Code through the relay
  relay agy [args]     start Antigravity through the relay
  relay status [--json]
  relay pool [--json]  who shares each agent right now and what is left, if the admin shows
                       the pool in the apps
  relay account [claude|codex|antigravity] [--json] [--port P]
                       the relay as a separate account for other apps: home, env, proxy state
  relay account check [claude|codex|antigravity] [--client-name NAME] [--json] [--port P]
                       check that account end to end, without spending tokens
  relay skill path     the folder of the skill a coding agent reads to set the account up in
                       an app (kept current in the app's home); relay skill print: its text
  relay send-logs      send this device's log to the relay admin
  relay ask-donors     ask donors on the relay's Slack channel to come online (at most once
                       per 12 hours; the admin can pause it)
  relay owner [pause|resume <codex|claude|antigravity>]

Share extra login folders with repeatable --codex-home <dir>, --claude-home <dir> and --antigravity-home <dir>.

Files live in $RELAY_APP_HOME (default ~/.config/agent-relay; on macOS ~/Library/Application
Support/Agent Relay; on Windows %APPDATA%\\Agent Relay).";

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
    // Panics and reported errors are scrubbed and queued here, and reach the admin's error
    // tracker through the gateway once connected (see obs.rs).
    let _errors = relay_core::obs::init(&paths.home, "relay");
    if matches!(
        command.as_str(),
        "share" | "serve" | "codex" | "run" | "claude" | "agy" | "send-logs"
    ) {
        // The log "Send logs" uploads: the same lines as on the terminal.
        let _ = relay_core::log_to(&paths.relay_log());
    }
    rt.block_on(async move {
        match command.as_str() {
            // Everything after the agent name goes to the agent untouched, flags included.
            "codex" | "run" => run_agent("codex", rest, &paths).await,
            "claude" => run_agent("claude", rest, &paths).await,
            "agy" => run_agent("agy", rest, &paths).await,
            "circle" => cmd_circle(Args { rest }, &paths).await,
            "use" => cmd_use(Args { rest }, &paths).await,
            "serve" if circle::detect_mode(&paths) == circle::Mode::Conflict => fail(
                "Both gateway and private circle profiles exist in this app home. Run `relay use gateway` or `relay use circle` first.",
            ),
            "serve" if circle::detect_mode(&paths) == circle::Mode::Paused => fail(
                "Agent Relay is paused. Run `relay use gateway` or `relay use circle` first.",
            ),
            "serve" if circle::detect_mode(&paths) == circle::Mode::CorruptCircle => fail(
                "Saved private circle state is unreadable. Run `relay circle leave` to reset it.",
            ),
            "serve" if circle::detect_mode(&paths) == circle::Mode::CorruptGateway => fail(
                "Saved gateway credentials are incomplete. Run `relay leave` and join again.",
            ),
            "serve" if circle::detect_mode(&paths) == circle::Mode::Circle
                && rest.iter().any(|a| a == "--share") =>
            {
                fail(
                    "In a circle, choose shared logins with relay circle limits, then run relay serve",
                )
            }
            "serve" if circle::detect_mode(&paths) == circle::Mode::Circle => {
                cmd_circle(
                    Args {
                        rest: std::iter::once("start".into()).chain(rest).collect(),
                    },
                    &paths,
                )
                .await
            }
            "join" => cmd_join(Args { rest }, &paths).await,
            "web" => cmd_web(Args { rest }, &paths).await,
            "share" => cmd_share(Args { rest }, &paths, true).await,
            "serve" => cmd_share(Args { rest }, &paths, false).await,
            "status" => cmd_status(Args { rest }, &paths).await,
            "account" => cmd_account(Args { rest }, &paths).await,
            "skill" => cmd_skill(Args { rest }, &paths),
            "send-logs" => cmd_send_logs(Args { rest }, &paths).await,
            "ask-donors" => cmd_ask_donors(Args { rest }, &paths).await,
            "pool" => cmd_pool(Args { rest }, &paths).await,
            "owner" => cmd_owner(rest, &paths),
            "leave" => cmd_leave(Args { rest }, &paths).await,
            // Windows: the installer's uninstall step takes the command off the PATH.
            #[cfg(windows)]
            "windows-path" => cmd_windows_path(rest),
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

async fn cmd_use(mut args: Args, paths: &Paths) -> ExitCode {
    if args.rest.is_empty() {
        return fail("Usage: relay use gateway | circle [ID] | pause");
    }
    let target = args.rest.remove(0);
    let circle_id = if !args.rest.is_empty() {
        Some(args.rest.remove(0))
    } else {
        None
    };
    if let Err(e) = args.done() {
        return fail(e);
    }
    let Some(parsed) = relay_core::engine::ActiveConnection::parse(&target) else {
        return fail("Usage: relay use gateway | circle [ID] | pause");
    };
    use relay_core::engine::{update_app_file, ActiveConnection};
    match parsed {
        relay_core::engine::ActiveConnection::Gateway => {
            let gid = match circle_id.or_else(|| config::active_gateway_id(paths)) {
                Some(id) => id,
                None => {
                    return fail(
                        "No Team Gateway is joined yet. Run `relay join <invite link>` first.",
                    )
                }
            };
            let gp = match config::gateway_paths(paths, &gid) {
                Ok(p) => p,
                Err(e) => return fail(e),
            };
            if config::load(&gp).is_err() {
                return fail(format!("Team Gateway `{gid}` is missing or incomplete."));
            }
            if let Err(e) = circle::stop_all_external(paths, None).await {
                return fail(e);
            }
            let saved = update_app_file(paths, |f| {
                f.active_connection = ActiveConnection::Gateway;
                f.active_gateway = gid.clone();
                f.circle_started = false;
                Ok(())
            });
            if let Err(e) = saved {
                return fail(e);
            }
            println!("Active connection set to Team Gateway `{gid}`.");
        }
        relay_core::engine::ActiveConnection::Circle => {
            let cid = match circle_id.or_else(|| circle::active_circle_id(paths)) {
                Some(id) => id,
                None => {
                    return fail(
                        "No Private Circle exists yet. Run `relay circle create <name>` first.",
                    )
                }
            };
            let cp = match circle::circle_paths(paths, &cid) {
                Ok(p) => p,
                Err(e) => return fail(e),
            };
            if !cp.home.join("circle.json").exists() {
                return fail(format!("Private Circle `{cid}` was not found."));
            }
            if let Err(e) = circle::stop_all_external(paths, Some(&cid)).await {
                return fail(e);
            }
            let saved = update_app_file(paths, |f| {
                f.active_connection = ActiveConnection::Circle;
                f.active_circle = cid.clone();
                Ok(())
            });
            if let Err(e) = saved {
                return fail(e);
            }
            println!("Active connection set to Private Circle `{cid}`.");
        }
        relay_core::engine::ActiveConnection::Paused => {
            // Saved first, so that nothing starts again even if a circle will not stop.
            let saved = update_app_file(paths, |f| {
                f.active_connection = ActiveConnection::Paused;
                f.circle_started = false;
                Ok(())
            });
            let stopped = circle::stop_all_external(paths, None).await;
            if let Err(e) = saved.and(stopped) {
                return fail(e);
            }
            println!(
                "Agent Relay paused. Run `relay use gateway` or `relay use circle` to resume."
            );
        }
        relay_core::engine::ActiveConnection::Auto => {
            return fail("Usage: relay use gateway | circle [ID] | pause");
        }
    }
    ExitCode::SUCCESS
}

async fn cmd_leave(args: Args, paths: &Paths) -> ExitCode {
    if let Err(e) = args.done() {
        return fail(e);
    }
    let gateway = config::load_active(paths).ok().map(|(d, _)| d.gateway);
    let engine = relay_core::engine::Engine::new(paths.clone());
    if let Err(e) = engine.leave_relay().await {
        return fail(e);
    }
    match gateway {
        Some(gw) => println!("Left {gw}. Local device credentials cleared."),
        None => println!("Not joined to a gateway. Cleared any leftover local relay state."),
    }
    ExitCode::SUCCESS
}

async fn cmd_circle(mut args: Args, paths: &Paths) -> ExitCode {
    use serde_json::json;
    let action = if args.rest.is_empty() {
        "peers".into()
    } else {
        args.rest.remove(0)
    };
    if action == "list" {
        let as_json = args.flag("--json");
        if let Err(e) = args.done() {
            return fail(e);
        }
        let list = circle::list_circles(paths);
        let active = circle::active_circle_id(paths);
        if as_json {
            println!("{}", json!({"active": active, "circles": list}));
        } else if list.is_empty() {
            println!("No private circles saved.");
        } else {
            for c in &list {
                let id = c["id"].as_str().unwrap_or("");
                let mark = if active.as_deref() == Some(id) {
                    "*"
                } else {
                    " "
                };
                println!(
                    "{mark} {id} · {} ({} friends)",
                    c["name"].as_str().unwrap_or("Private circle"),
                    c["peers"].as_u64().unwrap_or(0)
                );
            }
        }
        return ExitCode::SUCCESS;
    }
    if action == "start" {
        let renew = args.flag("--new-key");
        let cid = match args.value("--circle") {
            Ok(v) => v,
            Err(e) => return fail(e),
        };
        let port = match args.parsed("--port") {
            Ok(v) => v.unwrap_or(config::SERVE_PORT),
            Err(e) => return fail(e),
        };
        if let Err(e) = args.done() {
            return fail(e);
        }
        let target_id = cid
            .or_else(|| circle::active_circle_id(paths))
            .unwrap_or_else(|| "default".into());
        let service = match circle::start_circle(paths, &target_id, port, renew, &json!({})).await {
            Ok(s) => s,
            Err(e) => return fail(e),
        };
        let shutdown = service.shutdown_signal();
        println!("Circle running on 127.0.0.1:{}. Keep this open. Use relay circle invite or relay circle peers in another terminal.",service.port);
        tokio::select! {
            _ = wait_for_stop() => {}
            _ = shutdown.requested() => {}
        }
        service.stop().await;
        return ExitCode::SUCCESS;
    }
    let parsed = (|| -> Result<_, String> {
        let mut a = json!({"op":action});
        let as_json = args.flag("--json");
        if args.flag("--new") {
            a["new"] = json!(true);
        }
        if let Some(cid) = args.value("--circle")? {
            a["circle_id"] = json!(cid);
        }
        match action.as_str() {
            "policy" | "admin" => return circle_admin_args(&action, &mut args, a, as_json),
            "create" | "join" | "preview" => {
                if action != "preview" {
                    if let Some(name) = args.value("--my-name")? {
                        a["my_name"] = json!(name);
                    }
                }
                if action == "create" {
                    if args.rest.len() != 1 {
                        return Err("Give the circle one name: relay circle create <name>".into());
                    }
                    a["name"] = json!(args.rest.remove(0));
                    return Ok((a, as_json));
                }
                if action == "join" {
                    for (flag, field) in [
                        ("--use-pool-cap", "apply_policy_pool"),
                        ("--use-member-cap", "apply_policy_member"),
                        ("--allow-non-admin", "allow_non_admin_invite"),
                    ] {
                        if args.flag(flag) {
                            a[field] = json!(true);
                        }
                    }
                }
                if action == "preview" {
                    a["op"] = json!("invite_preview");
                }
                if args.rest.len() > 1 {
                    return Err("Invalid circle arguments. See relay help.".into());
                }
                let mut code = args.rest.pop().unwrap_or_default();
                if code.is_empty() {
                    eprintln!("Paste the private invite code");
                    std::io::stdin()
                        .read_line(&mut code)
                        .map_err(|_| "Cannot read invite")?;
                }
                a["code"] = json!(code.trim());
            }
            "name" | "my_name" => {
                if args.rest.len() != 1 {
                    return Err("Give your display name: relay circle name <name>".into());
                }
                a["op"] = json!("my_name");
                a["my_name"] = json!(args.rest.remove(0));
            }
            "invite" | "peers" | "leave" | "stop" => {}
            "clear-invites" | "clear_invites" => {
                a["op"] = json!("clear_invites");
            }
            "pause" => {
                a["op"] = json!("pause");
                a["paused"] = json!(true);
            }
            "resume" => {
                a["op"] = json!("pause");
                a["paused"] = json!(false);
            }
            "approve" | "revoke" | "limits" => {
                if action == "approve" {
                    a["phrase"] = json!(args.value("--phrase")?);
                    if let Some(label) = args.value("--label")? {
                        a["label"] = json!(label);
                    }
                    a["may_consume"] = json!(args.flag("--share"));
                    a["may_receive_prompts"] = json!(args.flag("--receive"));
                }
                if action == "limits" {
                    let list = args
                        .value("--providers")?
                        .ok_or("Choose --providers codex,claude,antigravity or none")?;
                    a["providers"] = if list == "none" {
                        json!([])
                    } else {
                        json!(list.split(',').collect::<Vec<_>>())
                    };
                }
                if action != "revoke" {
                    let five: Option<u64> = args.parsed("--5h")?;
                    let week: Option<u64> = args.parsed("--week")?;
                    let slots: Option<u32> = args.parsed("--slots")?;
                    if action == "limits" || five.is_some() || week.is_some() || slots.is_some() {
                        a["limits"] = json!({"five_hours":five.ok_or("Set --5h, --week and --slots")?,
                            "week":week.ok_or("Set --5h, --week and --slots")?,"slots":slots.ok_or("Set --5h, --week and --slots")?});
                    }
                }
                if action != "limits" {
                    a["id"] = json!(args
                        .rest
                        .pop()
                        .ok_or("Supply the friend ID from relay circle peers")?);
                }
            }
            _ => return Err(HELP.into()),
        }
        if !args.rest.is_empty() {
            return Err("Invalid circle arguments. See relay help.".into());
        }
        Ok((a, as_json))
    })();
    let (mut a, as_json) = match parsed {
        Ok(a) => a,
        Err(e) => return fail(e),
    };
    if a["op"] == "policy_apply" {
        if let Err(e) = confirm_caps(paths, &mut a).await {
            return fail(e);
        }
    }
    let view = match circle::command(paths, &a).await {
        Ok(v) => v,
        Err(e) => return fail(e),
    };
    if as_json {
        println!("{view}");
    } else if view["left"].as_bool() == Some(true) {
        println!("Left the private circle. Local circle credentials cleared.");
    } else if let Some(stopped) = view["stopped"].as_bool() {
        if !stopped {
            return fail(
                "The circle is still running: its process did not stop. Close it and try again.",
            );
        }
        println!("Circle stopped.");
    } else if matches!(action.as_str(), "name" | "my_name") {
        let current = view["my_name"].as_str().unwrap_or_default();
        let joined = view["joined_name"].as_str().unwrap_or_default();
        if !joined.is_empty() && joined != current {
            println!("Display name: {current} (joined as \"{joined}\")");
        } else {
            println!("Display name: {current}");
        }
    } else if action == "preview" {
        print_preview(&view);
    } else if matches!(action.as_str(), "policy" | "admin") {
        print_admins(&view);
    } else if let Some(code) = view["code"].as_str() {
        println!("{code}");
    } else {
        let providers: Vec<_> = view["providers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect();
        let agents = if providers.is_empty() {
            "none".into()
        } else {
            providers.join(", ")
        };
        let lim = &view["limits"];
        println!(
            "{} · {}\nShared agents: {} · Limits: {} / 5h, {} / week, {} slots",
            view["name"].as_str().unwrap_or_default(),
            view["id"].as_str().unwrap_or_default(),
            agents,
            lim["five_hours"].as_u64().unwrap_or_default(),
            lim["week"].as_u64().unwrap_or_default(),
            lim["slots"].as_u64().unwrap_or_default(),
        );
        for p in view["peers"].as_array().into_iter().flatten() {
            let id = p["id"].as_str().unwrap_or_default();
            let short = &id[..id.len().min(12)];
            let label = p["label"].as_str().unwrap_or_default();
            let remote = p["remote_name"].as_str().unwrap_or_default();
            let joined = p["joined_name"].as_str().unwrap_or_default();
            let display = if !label.is_empty() { label } else { remote };
            let mut who = if display.is_empty() {
                short.to_string()
            } else {
                format!("{display} ({short})")
            };
            if !joined.is_empty() && !remote.is_empty() && joined != remote && joined != display {
                who.push_str(&format!(" [joined as \"{joined}\"]"));
            }
            let pl = &p["limits"];
            println!(
                "{who}  {}  \"{}\"  share={} receive={}  ({}/5h, {}/wk, {} slots)",
                p["status"].as_str().unwrap_or_default(),
                p["phrase"].as_str().unwrap_or_default(),
                p["may_consume"].as_bool().unwrap_or(false),
                p["may_receive_prompts"].as_bool().unwrap_or(false),
                pl["five_hours"].as_u64().unwrap_or_default(),
                pl["week"].as_u64().unwrap_or_default(),
                pl["slots"].as_u64().unwrap_or_default(),
            );
        }
        if matches!(action.as_str(), "join" | "create") {
            println!("Run relay circle start. Compare all four words before approving a friend.");
        }
    }
    ExitCode::SUCCESS
}

type CircleArgs = Result<(serde_json::Value, bool), String>;

/// `relay circle policy ...` and `relay circle admin ...`.
fn circle_admin_args(
    group: &str,
    args: &mut Args,
    mut a: serde_json::Value,
    as_json: bool,
) -> CircleArgs {
    use serde_json::json;
    let sub = if args.rest.is_empty() {
        "show".to_string()
    } else {
        args.rest.remove(0)
    };
    match (group, sub.as_str()) {
        (_, "show") => a["op"] = json!("peers"),
        ("policy", "set") => {
            a["op"] = json!("policy_set");
            if let Some(text) = args.value("--welcome")? {
                a["welcome"] = json!(text);
            }
            for cap in ["pool", "member"] {
                let five: Option<u64> = args.parsed(&format!("--{cap}-5h"))?;
                let week: Option<u64> = args.parsed(&format!("--{cap}-week"))?;
                match (five, week) {
                    (Some(five), Some(week)) => {
                        a[cap] = json!({"five_hours": five, "week": week});
                    }
                    (None, None) => {}
                    _ => return Err(format!("Set both --{cap}-5h and --{cap}-week")),
                }
            }
            if let Some(list) = args.value("--providers")? {
                a["providers"] = if list == "none" {
                    json!([])
                } else {
                    json!(list.split(',').collect::<Vec<_>>())
                };
            }
            if let Some(rule) = args.value("--invites")? {
                a["invites"] = json!(rule);
            }
            a["start_again"] = json!(args.flag("--start-again"));
        }
        ("policy", "apply") => {
            a["op"] = json!("policy_apply");
            a["pool"] = json!(args.flag("--pool"));
            a["member"] = json!(args.flag("--member"));
            a["yes"] = json!(args.flag("--yes"));
        }
        ("admin", "add" | "remove" | "transfer" | "pin" | "claim") => {
            a["op"] = json!(format!("admin_{sub}"));
            a["confirm"] = json!(args.flag("--confirm"));
            a["start_again"] = json!(args.flag("--start-again"));
            if sub != "claim" {
                a["id"] = json!(args
                    .rest
                    .pop()
                    .ok_or("Supply the friend ID from relay circle peers")?);
            }
        }
        _ => return Err(HELP.into()),
    }
    if !args.rest.is_empty() {
        return Err("Invalid circle arguments. See relay help.".into());
    }
    Ok((a, as_json))
}

/// Fills in the policy version for `policy apply`, and asks for `--yes` when a recommended cap
/// is higher than the person's own.
async fn confirm_caps(paths: &Paths, a: &mut serde_json::Value) -> Result<(), String> {
    use serde_json::json;
    let mut look = json!({"op": "peers"});
    look["circle_id"] = a["circle_id"].clone();
    let view = circle::command(paths, &look).await?;
    let policy = &view["policy"];
    if policy.is_null() {
        return Err("This circle has no recommended limits.".into());
    }
    a["epoch"] = policy["epoch"].clone();
    a["seq"] = policy["seq"].clone();
    if let Some(rev) = view["revision"].as_u64() {
        a["expected_revision"] = json!(rev);
    }
    let mut raised = Vec::new();
    let mut compare = |who: &str, own: &serde_json::Value, new: &serde_json::Value| {
        for (window, name) in [("five_hours", "5 h"), ("week", "week")] {
            let (own, new) = (own[window].as_u64(), new[window].as_u64());
            if new > own {
                raised.push(format!(
                    "{who}: {} -> {} / {name}",
                    own.unwrap_or_default(),
                    new.unwrap_or_default()
                ));
            }
        }
    };
    if a["pool"] == true {
        compare("whole pool", &view["limits"], &policy["pool"]);
    }
    if a["member"] == true {
        for p in view["peers"].as_array().into_iter().flatten() {
            // Without a cap of their own, a friend is held by the pool's.
            if p["custom_limits"] == true {
                let id = p["id"].as_str().unwrap_or_default();
                compare(&id[..id.len().min(12)], &p["limits"], &policy["member"]);
            }
        }
    }
    if !raised.is_empty() && a["yes"] != true {
        return Err(format!(
            "This raises your limits:\n  {}\nAdd --yes to do it.",
            raised.join("\n  ")
        ));
    }
    Ok(())
}

fn who(admin: &serde_json::Value) -> String {
    let id = admin["id"].as_str().unwrap_or_default();
    let short = &id[..id.len().min(12)];
    match admin["label"].as_str().unwrap_or_default() {
        label if label.is_empty() || label == short => short.to_string(),
        label => format!("{label} ({short})"),
    }
}

fn print_policy(policy: &serde_json::Value) {
    if policy.is_null() {
        println!("No policy.");
        return;
    }
    if let Some(text) = policy["welcome"].as_str().filter(|t| !t.is_empty()) {
        println!("Welcome: {text}");
    }
    for (field, name) in [("pool", "whole pool"), ("member", "each friend")] {
        let cap = &policy[field];
        if let (Some(five), Some(week)) = (cap["five_hours"].as_u64(), cap["week"].as_u64()) {
            println!("Recommended cap, {name}: {five} / 5h, {week} / week");
        }
    }
    let agents: Vec<_> = policy["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect();
    if !agents.is_empty() {
        println!("Recommended agents: {}", agents.join(", "));
    }
    println!(
        "Who may invite: {}",
        match policy["invites"].as_str() {
            Some("admins") => "admins only (older apps can ignore this)",
            Some("anyone") => "anyone",
            _ => "a rule this version does not know",
        }
    );
}

fn print_admins(view: &serde_json::Value) {
    println!(
        "{} · your role: {}",
        view["name"].as_str().unwrap_or_default(),
        view["role"].as_str().unwrap_or_default().replace('_', "-")
    );
    match view["admin"].as_object() {
        Some(_) => println!(
            "Admin: {}{}",
            who(&view["admin"]),
            match view["admin"]["verified"].as_str() {
                Some("anchored") => " · verified for this circle",
                Some("pinned") => " · trusted by you",
                _ => " · not verified: relay circle admin pin <id> if you know this is right",
            }
        ),
        None => println!("No admin recorded."),
    }
    for a in view["admins"].as_array().into_iter().flatten() {
        println!("Co-admin: {}", who(a));
    }
    if view["transfer_pending"] == true {
        println!("Transfer pending: the new admin's app has not confirmed yet.");
    }
    if view["admin_conflict"] == true {
        println!("Warning: there are two different admin records. Ask the admin which is right.");
    }
    print_policy(&view["policy"]);
}

fn print_preview(view: &serde_json::Value) {
    println!("{}", view["name"].as_str().unwrap_or_default());
    if !view["admin"].is_null() {
        println!("Admin: {}", who(&view["admin"]));
    }
    println!(
        "Invited by: {} ({})",
        who(&view["inviter"]),
        view["inviter"]["role"]
            .as_str()
            .unwrap_or_default()
            .replace('_', "-")
    );
    match view["governance"].as_str() {
        Some("verified") => print_policy(&view["policy"]),
        Some("invalid") => println!("The admin details in this invite are not valid."),
        _ => println!("Admin details arrive after pairing."),
    }
    if view["already_joined"] == true {
        println!("You are already in this circle.");
    }
    println!("Nothing is shared until you turn it on.");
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
        config::key_place(paths)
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
        let mut folders = Vec::new();
        for (provider, flag) in [
            (provider::Provider::Codex, "--codex-home"),
            (provider::Provider::Claude, "--claude-home"),
            (provider::Provider::Antigravity, "--antigravity-home"),
        ] {
            while let Some(value) = args.value(flag)? {
                let folder = relay_core::login_finder::Folder::manual(provider, &value)
                    .ok_or_else(|| format!("{flag} needs a folder path"))?;
                if !folder.path.is_dir() {
                    return Err(format!("{flag} does not name an existing folder"));
                }
                folders.push(folder);
            }
        }
        if !folders.is_empty() && !share {
            return Err("Login folders require sharing.".into());
        }
        args.done()?;
        Ok((
            share,
            serve,
            slots.clamp(1, protocol::messages::MAX_SLOTS),
            stop_at,
            port,
            (!no_panel).then_some(panel_port),
            new_key,
            folders,
        ))
    })();
    let (share, serve, slots, stop_at, port, panel_port, new_key, folders) = match parsed {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let (device, key) = match config::load_active(paths) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    let slots = slots.clamp(1, protocol::messages::MAX_SLOTS);
    if share && device.shares() {
        let logins = Logins::from_env();
        for p in provider::Provider::ALL {
            match logins.read(p) {
                Ok(_) => println!("  {} login on this device: found", p.name()),
                Err(e) => println!("  {} login on this device: missing ({e})", p.name()),
            }
        }
    }
    let opts = session::Options {
        share,
        serve,
        slots,
        stop_at,
        port,
        panel_port,
        new_key,
        refresh: true,
        require_login: true,
        folders,
        ..session::Options::default()
    };
    let mut running = match Session::start(paths, device.clone(), key, &opts).await {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    if let Some(donor) = &running.donor {
        let names: Vec<&str> = std::iter::once(donor)
            .chain(running.link.accounts.values())
            .flat_map(|d| d.current_logins().into_iter().map(|p| p.name()))
            .collect();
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
        if let Some(pp) = running.panel_port {
            relay_core::panel::announce(pp, &donor.panel_key());
        }
    }
    if let Some(served) = &running.served {
        let url = &served.url;
        let k = &served.key;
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
    }

    tokio::select! {
        fatal = running.wait() => {
            if let Some(f) = fatal {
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

/// `relay web`: headless full Agent Relay web UI on loopback (`127.0.0.1`), backed by the same
/// [`relay_core::engine::Engine`] as the desktop app. Reached from another computer over SSH
/// port forwarding (`ssh -L <port>:127.0.0.1:<port> <host>`).
async fn cmd_web(mut args: Args, paths: &Paths) -> ExitCode {
    let sub = args
        .rest
        .first()
        .filter(|a| matches!(a.as_str(), "install" | "url" | "status" | "uninstall"))
        .cloned();
    if sub.is_some() {
        args.rest.remove(0);
    }
    match sub.as_deref() {
        Some("install") => return cmd_web_install(args, paths),
        Some("url") => return cmd_web_url(args, paths),
        Some("status") => return cmd_web_status(args, paths),
        Some("uninstall") => return cmd_web_uninstall(args),
        _ => {}
    }
    let parsed = (|| -> Result<_, String> {
        let port: Option<u16> = args.parsed("--port")?;
        let new_key = args.flag("--new-key");
        let auto_start = args.flag("--start");
        args.done()?;
        Ok((port, new_key, auto_start))
    })();
    let (port_arg, new_key, auto_start) = match parsed {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let engine = relay_core::engine::Engine::new(paths.clone());
    let _ = relay_core::log_to(&engine.log_path());
    say(&format!(
        "Agent Relay {} web mode starting on {}",
        config::version(),
        config::os()
    ));
    let cfg = match relay_core::web::load_or_save_config(paths, port_arg, new_key) {
        Ok(c) => c,
        Err(e) => return fail(format!("Cannot save the web UI key: {e}")),
    };
    let port = port_arg.unwrap_or(cfg.port);
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => l,
        Err(e) => return fail(format!("Cannot listen on 127.0.0.1:{port}: {e}")),
    };
    let bound = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    let auto_start_gw = auto_start
        && config::load_active(paths).is_ok()
        && !engine
            .app_file()
            .gw_started(&config::active_gateway_id(paths).unwrap_or_else(|| "default".into()));
    if auto_start_gw {
        let _ = relay_core::skill::ensure(paths);
        if let Err(e) = engine.start(None, engine.app_file().keep_fresh).await {
            say(&format!("! auto-start failed: {e}"));
        }
    } else {
        engine.boot().await;
    }
    say(&format!("● web app listening on http://127.0.0.1:{bound}"));
    // Print the secret URL to stdout only (never via `say`, so it stays out of uploaded logs).
    print_web_guide(bound, &cfg.key, paths);
    let server = tokio::spawn(relay_core::web::serve(listener, engine.clone(), cfg.key));
    wait_for_stop().await;
    say("■ stopping");
    server.abort();
    engine.stop().await;
    ExitCode::SUCCESS
}

fn ssh_target_hint() -> String {
    let user = std::env::var("USER")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "user".into());
    format!("{user}@{}", config::host_name())
}

fn print_web_guide(port: u16, key: &str, paths: &Paths) {
    let target = ssh_target_hint();
    println!();
    println!("  1. On your laptop, forward the web UI port over SSH:");
    println!("     ssh -L {port}:127.0.0.1:{port} {target}");
    println!();
    println!("  2. Open this link in your browser:");
    println!("     http://127.0.0.1:{port}/#{key}");
    println!();
    println!(
        "  Key file: {} (rotate with: relay web --new-key)",
        paths.home.join("web.json").display()
    );
}

fn cmd_web_url(args: Args, paths: &Paths) -> ExitCode {
    if let Err(e) = args.done() {
        return fail(e);
    }
    let cfg = match relay_core::web::load_or_save_config(paths, None, false) {
        Ok(c) => c,
        Err(e) => return fail(format!("Cannot load the web UI key: {e}")),
    };
    print_web_guide(cfg.port, &cfg.key, paths);
    ExitCode::SUCCESS
}

fn systemd_unit_path() -> std::path::PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        std::path::PathBuf::from(xdg).join("systemd/user/agent-relay.service")
    } else {
        config::home_dir().join(".config/systemd/user/agent-relay.service")
    }
}

fn cmd_web_install(mut args: Args, paths: &Paths) -> ExitCode {
    let parsed = (|| -> Result<_, String> {
        let port: Option<u16> = args.parsed("--port")?;
        let new_key = args.flag("--new-key");
        args.done()?;
        Ok((port, new_key))
    })();
    let (port_arg, new_key) = match parsed {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let cfg = match relay_core::web::load_or_save_config(paths, port_arg, new_key) {
        Ok(c) => c,
        Err(e) => return fail(format!("Cannot save the web UI key: {e}")),
    };
    let port = port_arg.unwrap_or(cfg.port);
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return fail(format!("Cannot locate this relay binary: {e}")),
    };
    if !cfg!(target_os = "linux") {
        println!("Background systemd install is for Linux servers. Run directly instead:");
        println!("  {} web --start --port {port}", exe.display());
        print_web_guide(port, &cfg.key, paths);
        return ExitCode::SUCCESS;
    }
    let unit_path = systemd_unit_path();
    let app_home = std::env::var_os("RELAY_APP_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let path_env = std::env::var("PATH").ok();
    let unit = relay_core::web::systemd_unit(&exe, port, path_env.as_deref(), app_home.as_deref());
    if let Some(parent) = unit_path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return fail(format!("Cannot create {}: {e}", parent.display()));
        }
    }
    if let Err(e) = std::fs::write(&unit_path, unit) {
        return fail(format!("Cannot write {}: {e}", unit_path.display()));
    }
    let run_ctl = |sub: &[&str]| {
        std::process::Command::new("systemctl")
            .arg("--user")
            .args(sub)
            .output()
    };
    let ok = run_ctl(&["daemon-reload"]).is_ok_and(|o| o.status.success())
        && run_ctl(&["enable", "agent-relay.service"]).is_ok_and(|o| o.status.success())
        && run_ctl(&["restart", "agent-relay.service"]).is_ok_and(|o| o.status.success());
    if !ok {
        let _ = std::fs::remove_file(&unit_path);
        println!(
            "! systemd --user is not available in this session (for example inside a container)."
        );
        println!("  Start Agent Relay in tmux or screen instead:");
        println!("    {} web --start --port {port}", exe.display());
        print_web_guide(port, &cfg.key, paths);
        return ExitCode::SUCCESS;
    }
    let mut linger_ok = false;
    if let Ok(user) = std::env::var("USER") {
        if !user.is_empty() {
            linger_ok = std::process::Command::new("loginctl")
                .args(["enable-linger", &user])
                .output()
                .is_ok_and(|o| o.status.success());
        }
    }
    println!("● Agent Relay is running in the background (agent-relay.service).");
    if linger_ok {
        println!("  Lingering is enabled — it will keep running 24/7 after you close SSH.");
    } else {
        println!(
            "  To keep it running after you close SSH, run once: sudo loginctl enable-linger $USER"
        );
    }
    print_web_guide(port, &cfg.key, paths);
    println!("  Helpful commands:");
    println!(
        "    {} web url         show the browser link again",
        exe.display()
    );
    println!(
        "    {} web status      check the background service",
        exe.display()
    );
    println!(
        "    {} web uninstall   stop and remove the background service",
        exe.display()
    );
    ExitCode::SUCCESS
}

fn cmd_web_status(args: Args, paths: &Paths) -> ExitCode {
    if let Err(e) = args.done() {
        return fail(e);
    }
    if cfg!(target_os = "linux") {
        let out = std::process::Command::new("systemctl")
            .args(["--user", "is-active", "agent-relay.service"])
            .output();
        match out {
            Ok(o) => {
                let state = String::from_utf8_lossy(&o.stdout).trim().to_string();
                println!(
                    "Service agent-relay.service: {}",
                    if state.is_empty() { "inactive" } else { &state }
                );
            }
            Err(_) => println!("Service agent-relay.service: systemd --user unavailable"),
        }
    }
    if let Ok(cfg) = relay_core::web::load_or_save_config(paths, None, false) {
        print_web_guide(cfg.port, &cfg.key, paths);
    }
    ExitCode::SUCCESS
}

fn cmd_web_uninstall(args: Args) -> ExitCode {
    if let Err(e) = args.done() {
        return fail(e);
    }
    if !cfg!(target_os = "linux") {
        return fail("systemd user service uninstall is only for Linux.");
    }
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "disable", "--now", "agent-relay.service"])
        .status();
    let unit_path = systemd_unit_path();
    let _ = std::fs::remove_file(&unit_path);
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .status();
    println!("● Stopped and removed agent-relay.service.");
    ExitCode::SUCCESS
}

async fn wait_for_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn run_agent(agent: &str, extra: Vec<String>, paths: &Paths) -> ExitCode {
    let Some(found) = launch::which_fresh(agent) else {
        let how = launch::INSTALL
            .iter()
            .find(|(a, _)| *a == agent)
            .map(|(_, h)| *h)
            .unwrap_or("");
        return fail(format!(
            "{agent} CLI not found. Install it with: {how} (if you just installed it, open a new terminal and try again)"
        ));
    };
    let mut _service = None;
    let mode = circle::detect_mode(paths);
    if mode == circle::Mode::Conflict {
        return fail(
            "Both gateway and private circle profiles exist in this app home. Open Agent Relay to choose one, or run `relay use gateway` or `relay use circle`.",
        );
    }
    if mode == circle::Mode::Paused {
        return fail(
            "Agent Relay is paused. Resume Team Gateway or a Private Circle in Agent Relay (or run `relay use gateway` / `relay use circle`).",
        );
    }
    if mode == circle::Mode::CorruptCircle {
        return fail(
            "Saved private circle state is unreadable. Run `relay circle leave` to reset it.",
        );
    }
    if mode == circle::Mode::CorruptGateway {
        return fail("Saved gateway credentials are incomplete. Run `relay leave` and join again.");
    }
    let (local, local_key) = if mode == circle::Mode::Circle {
        let port = account::proxy_port(paths, None);
        let (url, key) = match account::prepare(paths, port) {
            Ok(v) => v,
            Err(e) => return fail(e),
        };
        match account::probe(&url, &key).await {
            account::Probe::Ready { gateway, .. } if gateway == "circle" => {}
            account::Probe::NotRunning(_) => {
                _service = match circle::start(paths, port, false, &serde_json::Value::Null).await {
                    Ok(s) => Some(s),
                    Err(e) => return fail(e),
                };
            }
            _ => return fail("Another proxy is running on the circle port"),
        }
        (url, key)
    } else {
        let (device, key) = match config::load_active(paths) {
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
        (local, local_key)
    };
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
        Ok(status) => ExitCode::from(exit_byte(status.code())),
        Err(e) => fail(e),
    }
}

/// The agent's exit status as ours: 0 to 255 as they are; anything else (killed by a signal,
/// or a Windows status such as 0xC000013A after Ctrl-C) is a failure, never 0.
fn exit_byte(code: Option<i32>) -> u8 {
    match code {
        Some(c) if (0..=255).contains(&c) => c as u8,
        _ => 1,
    }
}

/// `relay windows-path add|remove` (Windows, not in the help): puts the folder of this
/// `relay.exe` on the person's own PATH, or takes it off. The app's "Install the relay
/// command" adds it; the uninstaller removes it.
#[cfg(windows)]
fn cmd_windows_path(rest: Vec<String>) -> ExitCode {
    let dir = match std::env::current_exe() {
        Ok(exe) => exe.parent().map(std::path::Path::to_path_buf),
        Err(e) => return fail(e),
    };
    let Some(dir) = dir else {
        return fail("no folder for relay.exe");
    };
    let done = match rest.first().map(String::as_str) {
        Some("add") => relay_core::windows::add_to_path(&dir),
        Some("remove") => relay_core::windows::remove_from_path(&dir),
        _ => return fail("usage: relay windows-path add|remove"),
    };
    match done {
        Ok(changed) => {
            println!(
                "{} {}",
                dir.display(),
                if changed {
                    "updated on the PATH"
                } else {
                    "unchanged"
                }
            );
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("Cannot change the PATH: {e}")),
    }
}

/// `relay send-logs`: the person's "Send logs". Uploads `relay.log` (scrubbed) and an info
/// file to the gateway, for the admin to download.
async fn cmd_send_logs(args: Args, paths: &Paths) -> ExitCode {
    if let Err(e) = args.done() {
        return fail(e);
    }
    let (device, key) = match config::load_active(paths) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    std::env::set_var("RELAY_QUIET", "1");
    let link = match Link::new(device, key, None) {
        Ok(l) => Arc::new(l),
        Err(e) => return fail(e),
    };
    let runner = tokio::spawn(link.clone().run());
    let result = link.send_logs().await;
    link.shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(3), runner).await;
    match result {
        Ok(id) => {
            println!("Logs sent ({id}). The admin can download them from the dashboard.");
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

/// `relay ask-donors`: the person's "Ask donors to come online". The gateway posts to the
/// relay's Slack channel and tells donors who are not sharing; it keeps the 12-hour limit.
async fn cmd_ask_donors(args: Args, paths: &Paths) -> ExitCode {
    if let Err(e) = args.done() {
        return fail(e);
    }
    let (device, key) = match config::load_active(paths) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    std::env::set_var("RELAY_QUIET", "1");
    let link = match Link::new(device, key, None) {
        Ok(l) => Arc::new(l),
        Err(e) => return fail(e),
    };
    let runner = tokio::spawn(link.clone().run());
    let result = link.ask_donors().await;
    link.shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(3), runner).await;
    match result {
        Ok(reply) => {
            let (text, sent) = relay_core::alerts::outcome_text(&reply, config::now() as i64);
            if sent {
                println!("{text}");
                ExitCode::SUCCESS
            } else {
                fail(text)
            }
        }
        Err(e) => fail(e),
    }
}

/// `relay pool`: the read-only pool summary the gateway sends while the admin shows the pool
/// in the apps.
async fn cmd_pool(mut args: Args, paths: &Paths) -> ExitCode {
    let as_json = args.flag("--json");
    if let Err(e) = args.done() {
        return fail(e);
    }
    let (device, key) = match config::load_active(paths) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    std::env::set_var("RELAY_QUIET", "1");
    let link = match Link::new(device, key, None) {
        Ok(l) => Arc::new(l),
        Err(e) => return fail(e),
    };
    let runner = tokio::spawn(link.clone().run());
    let mut pool = None;
    if link.wait_up(Duration::from_secs(10)).await {
        // The gateway answers the first status; one without the pool never does.
        for _ in 0..50 {
            pool = link.pool();
            if pool.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let fatal = link.fatal();
    link.shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(3), runner).await;
    match (pool, fatal) {
        (Some(view), _) if as_json => {
            println!("{}", serde_json::json!({ "pool": view }));
            ExitCode::SUCCESS
        }
        (Some(view), _) => {
            println!("{}", relay_core::alerts::pool_text(view.as_ref()));
            ExitCode::SUCCESS
        }
        (None, Some(f)) => fail(f.message()),
        (None, None) => {
            fail("No pool summary from the gateway: it is unreachable, or older than this app.")
        }
    }
}

async fn cmd_status(mut args: Args, paths: &Paths) -> ExitCode {
    let as_json = args.flag("--json");
    if let Err(e) = args.done() {
        return fail(e);
    }
    let (device, key) = match config::load_active(paths) {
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
    let owner = relay_core::donor::read_owner(&paths.owner()).0.to_json();
    // Which account each agent's login belongs to, for the person reading this. Uses
    // `finder_identity`: never touches Codex/Claude Keychain items (so macOS never prompts),
    // while still reading Antigravity's `/usr/bin/security`-owned Keychain item.
    let logins = Logins::from_env();
    let _ = relay_core::skill::ensure(paths);
    let accounts: Vec<(provider::Provider, relay_core::donor::Identity)> = provider::Provider::ALL
        .iter()
        .map(|p| (*p, logins.finder_identity(*p)))
        .filter(|(_, id)| !id.is_empty())
        .collect();
    if as_json {
        let out = serde_json::json!({
            "home": paths.home, "gateway": device.gateway, "device_id": device.device_id,
            "person": welcome.as_ref().map(|w| w.person.clone()).unwrap_or(device.person.clone()),
            "roles": welcome.as_ref().map(|w| w.roles.clone()).unwrap_or(device.roles.clone()),
            "connected": up, "refused": fatal.as_ref().map(|f| f.message()),
            "warning": welcome.and_then(|w| w.warning), "owner": owner, "usage": store,
            "logins": accounts.iter().map(|(p, id)| (p.as_str().to_string(), id.to_json()))
                .collect::<serde_json::Map<_, _>>(),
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
        for (p, id) in &accounts {
            if let Some(label) = id.label() {
                println!("Login    {}: {label}", p.name());
            }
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

/// The agents named on the command line (`claude`, `codex`, `antigravity`), or the defaults.
fn agents(
    args: &mut Args,
    default: &[provider::Provider],
) -> Result<Vec<provider::Provider>, String> {
    let mut out = Vec::new();
    while let Some(i) = args
        .rest
        .iter()
        .position(|a| provider::Provider::parse(a).is_some())
    {
        let p = provider::Provider::parse(&args.rest.remove(i)).expect("parsed");
        if !out.contains(&p) {
            out.push(p);
        }
    }
    if out.is_empty() {
        out = default.to_vec();
    }
    Ok(out)
}

/// `relay account`: the relay as a separate Claude Code or Codex account in other apps.
async fn cmd_account(mut args: Args, paths: &Paths) -> ExitCode {
    if args.rest.first().map(String::as_str) == Some("check") {
        args.rest.remove(0);
        return cmd_account_check(args, paths).await;
    }
    let parsed = (|| -> Result<_, String> {
        let json = args.flag("--json");
        let port: Option<u16> = args.parsed("--port")?;
        let agents = agents(
            &mut args,
            &[
                provider::Provider::Claude,
                provider::Provider::Codex,
                provider::Provider::Antigravity,
            ],
        )?;
        args.done()?;
        Ok((json, port, agents))
    })();
    let (as_json, port, agents) = match parsed {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let not_set_up = |error: String, hint: &str| {
        if as_json {
            let out = serde_json::json!({
                "version": account::SCHEMA, "joined": false, "error": error, "hint": hint,
            });
            println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        } else {
            eprintln!("{error}\n{hint}");
        }
        ExitCode::from(exit::NOT_SET_UP)
    };
    let device = match circle::device(paths) {
        Ok(d) => d,
        Err(e) => {
            return not_set_up(
                e,
                "Ask your relay admin for an invite link, install the Agent Relay app from the gateway's /get/app page, and open the link (or run `relay join '<invite link>'`).",
            )
        }
    };
    if !device.uses() {
        return not_set_up(
            "This computer only shares; its invite does not use the pool.".into(),
            "Ask your relay admin for an invite that uses the pool, then join again with it (`relay join --force '<invite link>'`).",
        );
    }
    let port = account::proxy_port(paths, port);
    let (url, key) = match account::prepare(paths, port) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let probe = account::probe(&url, &key).await;
    let v = account::account_json(paths, &device, port, &url, &key, &probe, &agents);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        let list: Vec<account::Account> = agents
            .iter()
            .map(|&a| account::account(paths, a, &url, &key))
            .collect();
        print!("{}", account::account_text(&v, &list));
    }
    ExitCode::SUCCESS
}

/// `relay account check`: each step from this computer to the gateway, no model call.
async fn cmd_account_check(mut args: Args, paths: &Paths) -> ExitCode {
    let parsed = (|| -> Result<_, String> {
        let json = args.flag("--json");
        let port: Option<u16> = args.parsed("--port")?;
        let name = args.value("--client-name")?;
        let agents = agents(
            &mut args,
            &[provider::Provider::Claude, provider::Provider::Codex],
        )?;
        args.done()?;
        Ok((json, port, name, agents))
    })();
    let (as_json, port, name, agents) = match parsed {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    if name
        .as_deref()
        .is_some_and(|n| n.trim().is_empty() || n.len() > 64)
    {
        return fail("--client-name takes the app's name, 1 to 64 characters.");
    }
    let report = account::check(paths, port, &agents, name.as_deref()).await;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report.to_json()).unwrap_or_default()
        );
    } else {
        print!("{}", report.text());
        if let Some(line) = &report.admin_line {
            println!("\nFor your relay admin: {line}");
        }
    }
    ExitCode::from(report.exit)
}

/// `relay skill path` and `relay skill print`: the `agent-relay-account` skill, which a
/// coding agent reads to add the relay as an account in another app. `path` makes sure the
/// copy in the app's home is this version's and prints its folder.
fn cmd_skill(args: Args, paths: &Paths) -> ExitCode {
    let usage = "usage: relay skill path | relay skill print";
    match args.rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["path"] => match relay_core::skill::ensure(paths) {
            Ok(dir) => {
                println!("{}", dir.display());
                ExitCode::SUCCESS
            }
            Err(e) => fail(format!(
                "Cannot write the skill into {}: {e}",
                relay_core::skill::dir(paths).display()
            )),
        },
        ["print"] => {
            print!("{}", relay_core::skill::text());
            ExitCode::SUCCESS
        }
        _ => fail(format!("{usage}\n\n{HELP}")),
    }
}

/// `relay owner`: the owner's settings from the command line. A running `relay share`
/// picks them up within a second.
fn cmd_owner(rest: Vec<String>, paths: &Paths) -> ExitCode {
    let (mut owner, key, _) = relay_core::donor::read_owner(&paths.owner());
    match rest
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["show"] => {}
        [verb @ ("pause" | "resume"), agent] => {
            let Some(p) = provider::Provider::parse(agent) else {
                return fail("The agent is codex, claude or antigravity.");
            };
            owner.paused.retain(|x| *x != p);
            if *verb == "pause" {
                owner.paused.push(p);
                owner.paused.sort_by_key(|p| p.as_str());
            }
            let mut saved = owner.to_json();
            if let Some(k) = key {
                saved["key"] = serde_json::json!(k);
            }
            if let Err(e) = config::write_json(&paths.owner(), &saved) {
                return fail(e);
            }
        }
        _ => {
            return fail(format!(
                "usage: relay owner [pause|resume <codex|claude|antigravity>]\n\n{HELP}"
            ))
        }
    }
    println!("{}", owner.to_json());
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::exit_byte;

    #[test]
    fn the_agents_exit_status_passes_through() {
        assert_eq!(exit_byte(Some(0)), 0);
        assert_eq!(exit_byte(Some(130)), 130);
        assert_eq!(exit_byte(None), 1, "killed by a signal");
        // Windows: Ctrl-C ends a console program with 0xC000013A, negative as an i32.
        assert_eq!(exit_byte(Some(0xC000013A_u32 as i32)), 1);
        assert_eq!(exit_byte(Some(256)), 1);
    }
}
