//! Sub-agent fan-out: the real Codex and Claude Code CLIs spawn sub-agents through a pool of
//! several donors.
//!
//! Two consumers each run one Codex and one Claude Code thread at the same time. A scripted
//! stand-in provider makes every thread spawn sub-agents, some on another model of the same
//! provider. The checks: sub-agents spread over the donors that share their agent, each stays
//! on one donor, and no request ever reaches the other provider or a donor that does not
//! share its agent.
//!
//!     cargo test -p relay-tests --test fanout -- --nocapture
//!
//! Binaries and CLIs as in `e2e.rs`.

use relay_tests::http::{call, get_json, Body};
use relay_tests::standin::Fanout;
use relay_tests::{
    binaries, clean_env, command, now, read, read_json, run, wait_for, which, with, write, Checks,
    Output, Procs, Scratch,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

const GW: u16 = 18797;
const UP: u16 = 18910;
const SERVE: u16 = GW + 41;
const ADMIN: &str = "test-admin-token-0123456789";
const FANOUT: usize = 6;
/// Name and the agents it shares. Every donor device is signed in to both agents, so only
/// the share decides what a donor serves.
const DONORS: [(&str, &[&str]); 4] = [
    ("codex-only", &["codex"]),
    ("claude-only", &["claude"]),
    ("both-1", &["codex", "claude"]),
    ("both-2", &["codex", "claude"]),
];

fn login_of(agent: &str, name: &str) -> String {
    match agent {
        "codex" => format!("codex-login-of-{name}"),
        _ => format!("sk-ant-oat-claude-login-of-{name}"),
    }
}

fn s(v: impl ToString) -> String {
    v.to_string()
}

/// Whether a model belongs to the agent (`^(gpt-|o\d|codex-)` and `^claude-`).
fn own_model(agent: &str, model: &str) -> bool {
    if agent == "claude" {
        return model.starts_with("claude-");
    }
    let o_digit = model.len() > 1 && model.starts_with('o') && model.as_bytes()[1].is_ascii_digit();
    model.starts_with("gpt-") || model.starts_with("codex-") || o_digit
}

#[test]
fn fan_out() {
    let (gateway, relay) = binaries();
    let procs = Procs::default();
    let tmp = Scratch::new("relay-fanout-");
    let c = Checks::default();
    let provider = Fanout::start(UP).expect("the stand-in provider's port is free");
    let env = clean_env(&tmp.0);
    let relay_cmd = |args: &[&str], env: &[(String, String)]| command(&relay, args, env);
    let post = |path: &str, body: &Value, headers: &[(&str, &str)]| {
        call(GW, "POST", path, Body::Json(body), headers)
    };

    let genv = with(
        &env,
        &[
            ("RELAY_ADMIN_TOKEN", s(ADMIN)),
            ("RELAY_PORT", s(GW)),
            ("RELAY_DATA", s(tmp.join("data").display())),
            ("RELAY_PUBLIC_URL", format!("http://127.0.0.1:{GW}")),
            ("RELAY_MAX_DONORS", s(DONORS.len())),
        ],
    );
    procs.spawn(
        command(&gateway, &[], &genv),
        Some(&tmp.join("gateway.log")),
    );
    c.ok(
        "gateway starts",
        wait_for(15.0, || {
            call(GW, "GET", "/health", Body::None, &[]).status == 200
        }),
    );
    let cookie = post("/api/login", &json!({"token": ADMIN}), &[]).cookie();
    let admin: &[(&str, &str)] = &[("Cookie", &cookie)];
    let upstream = format!("http://127.0.0.1:{UP}");

    let mut owner: HashMap<String, (String, String)> = HashMap::new(); // login -> (donor, agent)
    let join = |link: &str, env: &[(String, String)], home: PathBuf| -> Output {
        let env = with(env, &[("RELAY_APP_HOME", s(home.display()))]);
        run(relay_cmd(&["join", link], &env), 30)
    };
    for (name, agents) in DONORS {
        let shares: serde_json::Map<String, Value> = agents
            .iter()
            .map(|a| (s(a), json!({"5h": 50, "week": 50})))
            .collect();
        let home = tmp.join(name);
        for agent in ["codex", "claude"] {
            owner.insert(login_of(agent, name), (s(name), s(agent)));
        }
        write(
            home.join(".codex/auth.json"),
            json!({"tokens": {"access_token": login_of("codex", name),
                              "account_id": format!("acct-{name}"), "refresh_token": "r"}})
            .to_string(),
        );
        write(
            home.join(".claude/.credentials.json"),
            json!({"claudeAiOauth": {"accessToken": login_of("claude", name), "refreshToken": "r",
                                     "expiresAt": (now() as i64 + 3600) * 1000}})
            .to_string(),
        );
        let denv = with(
            &env,
            &[
                ("HOME", s(home.display())),
                ("CODEX_HOME", s(home.join(".codex").display())),
                ("CLAUDE_CONFIG_DIR", s(home.join(".claude").display())),
                ("AGENT_RELAY_CODEX_UPSTREAM", upstream.clone()),
                ("AGENT_RELAY_CLAUDE_UPSTREAM", upstream.clone()),
                ("RELAY_APP_HOME", s(home.join(".relay").display())),
            ],
        );
        let link = post(
            "/api/invites",
            &json!({"name": name, "shares": shares}),
            admin,
        )
        .json()["link"]
            .as_str()
            .map(s)
            .unwrap_or_default();
        let out = join(&link, &denv, home.join(".relay"));
        c.check(
            &format!("donor {name} joins with an invite"),
            out.ok(),
            out.tail(),
        );
        procs.spawn(
            relay_cmd(&["share", "--slots", "8", "--no-panel"], &denv),
            Some(&tmp.join(format!("{name}.log"))),
        );
    }
    let link = post(
        "/api/invites",
        &json!({"name": "one-more", "shares": {"codex": {"5h": 5, "week": 5}}}),
        admin,
    )
    .json()["link"]
        .as_str()
        .map(s)
        .unwrap_or_default();
    let out = join(&link, &env, tmp.join("one-more"));
    c.check(
        "the pool takes RELAY_MAX_DONORS donors and no more",
        !out.ok() && out.stderr.contains("as many sharing devices"),
        out.tail(),
    );
    let state = || get_json(GW, "/api/state", admin);
    c.check(
        "every donor comes online",
        wait_for(20.0, || {
            state()["donors"]
                .as_array()
                .is_some_and(|d| d.len() == DONORS.len() && d.iter().all(|d| d["state"] == "ready"))
        }),
        state()["donors"].clone(),
    );

    let mut consumers = BTreeMap::new();
    for name in ["desk", "laptop"] {
        let budget = json!({"hour": 2_000_000, "day": 10_000_000, "parallel": 20});
        let home = tmp.join(name);
        std::fs::create_dir_all(home.join("work")).expect("folder");
        let cenv = with(
            &env,
            &[
                ("HOME", s(home.display())),
                ("RELAY_APP_HOME", s(home.join(".agent-relay").display())),
            ],
        );
        let link = post(
            "/api/invites",
            &json!({"name": name, "uses": true, "budget": budget}),
            admin,
        )
        .json()["link"]
            .as_str()
            .map(s)
            .unwrap_or_default();
        let out = join(&link, &cenv, home.join(".agent-relay"));
        c.check(&format!("consumer {name} set up"), out.ok(), out.tail());
        consumers.insert(name, (home, cenv));
    }

    let prompt = format!("FANOUT={FANOUT} spawn the sub-agents and wait for them.");
    let cli: [(&str, Vec<&str>); 2] = [
        (
            "codex",
            vec![
                "run",
                "exec",
                "--skip-git-repo-check",
                "--sandbox",
                "danger-full-access",
                "-c",
                "agents.max_threads=16",
                &prompt,
            ],
        ),
        (
            "claude",
            vec!["claude", "-p", &prompt, "--dangerously-skip-permissions"],
        ),
    ];
    let runs: Vec<(&str, &str, Option<Output>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = consumers
            .iter()
            .flat_map(|(name, (home, cenv))| {
                cli.iter()
                    .map(move |(agent, args)| (*name, *agent, args, home, cenv))
            })
            .map(|(name, agent, args, home, cenv)| {
                let relay = &relay;
                scope.spawn(move || {
                    if !which(agent) {
                        return (name, agent, None);
                    }
                    let mut cmd = command(relay, args, cenv);
                    cmd.current_dir(home.join("work"));
                    (name, agent, Some(run(cmd, 300)))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a CLI run"))
            .collect()
    });
    for (name, agent, out) in &runs {
        let label = format!("{name}: real {agent} CLI finishes a thread with {FANOUT} sub-agents");
        match out {
            Some(out) => c.check(
                &label,
                out.ok() && out.stdout.contains("ALL_DONE"),
                out.tail(),
            ),
            None => c.check(&label, false, "not installed"),
        }
    }

    let seen = provider.seen();
    let field = |r: &Value, k: &str| s(r[k].as_str().unwrap_or(""));
    for (agent, path) in [("codex", "/responses"), ("claude", "/v1/messages")] {
        let mine: Vec<&Value> = seen.iter().filter(|r| r["provider"] == agent).collect();
        let eligible: BTreeSet<String> = DONORS
            .iter()
            .filter(|(_, agents)| agents.contains(&agent))
            .map(|(n, _)| s(n))
            .collect();
        let unknown = (s("?"), s("?"));
        let donor_of = |r: &Value| owner.get(&field(r, "cred")).unwrap_or(&unknown).clone();
        let used: BTreeSet<(String, String)> = mine.iter().map(|r| donor_of(r)).collect();
        c.check(
            &format!("{agent}: requests carry only {agent} logins"),
            !mine.is_empty() && used.iter().all(|(_, a)| a == agent),
            &used,
        );
        c.check(
            &format!("{agent}: requests reach only donors that share {agent}"),
            used.iter().all(|(n, _)| eligible.contains(n)),
            &used,
        );
        let wrong: BTreeSet<(String, String)> = mine
            .iter()
            .filter(|r| {
                !field(r, "path").starts_with(path) || !own_model(agent, &field(r, "model"))
            })
            .map(|r| (field(r, "path"), field(r, "model")))
            .collect();
        c.check(
            &format!("{agent}: requests go only to its own provider path and models"),
            wrong.is_empty(),
            &wrong,
        );
        // One session per main thread and per sub-agent: where did each land?
        let mut homes: BTreeMap<(String, Option<i64>), BTreeSet<String>> = BTreeMap::new();
        for r in &mine {
            let task = (r["role"] == "sub").then(|| r["task"].as_i64()).flatten();
            homes
                .entry((field(r, "session"), task))
                .or_default()
                .insert(donor_of(r).0);
        }
        let subs: BTreeMap<_, _> = homes.iter().filter(|(k, _)| k.1.is_some()).collect();
        let turns = |k: &(String, Option<i64>)| {
            mine.iter()
                .filter(|r| {
                    r["role"] == "sub" && field(r, "session") == k.0 && r["task"].as_i64() == k.1
                })
                .count()
        };
        c.check(
            &format!(
                "{agent}: all {} sub-agents ran, each with two turns or more",
                2 * FANOUT
            ),
            subs.len() == 2 * FANOUT && subs.keys().all(|k| turns(k) >= 2),
            subs.len(),
        );
        let split: Vec<_> = homes.iter().filter(|(_, v)| v.len() > 1).collect();
        c.check(
            &format!("{agent}: every sub-agent and main thread stays on one donor"),
            split.is_empty(),
            &split,
        );
        let mut per: BTreeMap<String, usize> = BTreeMap::new();
        for v in homes.values() {
            if let Some(d) = v.iter().next() {
                *per.entry(d.clone()).or_default() += 1;
            }
        }
        let total: usize = per.values().sum();
        // Placement is fair by load, not by head count: sub-agents with the same prompt start
        // lean toward a donor that has it cached. Every donor is used and none takes over.
        c.check(
            &format!("{agent}: sessions spread over every donor sharing {agent}, none with more than half"),
            per.keys().cloned().collect::<BTreeSet<_>>() == eligible
                && per.values().all(|n| *n * 2 <= total),
            &per,
        );
        let threads: BTreeSet<&String> = subs.keys().map(|k| &k.0).collect();
        for session in threads {
            let spread: BTreeSet<&String> = subs
                .iter()
                .filter(|(k, _)| &k.0 == session)
                .filter_map(|(_, v)| v.iter().next())
                .collect();
            c.check(
                &format!(
                    "{agent}: the sub-agents of thread {} use more than one donor",
                    &session[..session.len().min(8)]
                ),
                spread.len() > 1,
                &spread,
            );
        }
        let models = |role: &str| -> BTreeSet<String> {
            mine.iter()
                .filter(|r| r["role"] == role)
                .map(|r| field(r, "model"))
                .collect()
        };
        let other: BTreeSet<String> = models("sub").difference(&models("main")).cloned().collect();
        c.check(
            &format!("{agent}: sub-agents can run on another {agent} model"),
            !other.is_empty(),
            &other,
        );
        let mut requests: BTreeMap<String, usize> = BTreeMap::new();
        for r in &mine {
            *requests.entry(donor_of(r).0).or_default() += 1;
        }
        println!("     {agent}: sessions per donor {per:?}, requests per donor {requests:?}");
    }

    // Codex hangs up on an answer once its last event arrives, before the stream ends: that
    // is a done request, not a failed or cancelled one.
    let st = state();
    let ended: BTreeSet<String> = st["recent"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| field(e, "phase"))
        .collect();
    c.check(
        "every relayed request is done, none failed or cancelled",
        st["totals"]["failed"] == 0 && ended.iter().all(|p| p == "done"),
        (&st["totals"], &ended),
    );

    // A sub-agent asking for the other provider's model is refused before any donor sees it.
    let (home, cenv) = &consumers["desk"];
    let app = home.join(".agent-relay");
    procs.spawn(
        relay_cmd(&["serve", "--port", &s(SERVE)], cenv),
        Some(&tmp.join("serve.log")),
    );
    wait_for(15.0, || app.join("local.json").exists());
    let key = format!(
        "Bearer {}",
        read_json(app.join("local.json"))["local_key"]
            .as_str()
            .unwrap_or("")
    );
    wait_for(15.0, || {
        call(
            SERVE,
            "GET",
            "/v1/whoami",
            Body::None,
            &[("Authorization", &key)],
        )
        .status
            == 200
    });
    let before = provider.seen().len();
    let signed = |path: &str, body: &Value, headers: &[(&str, &str)]| {
        let mut all = headers.to_vec();
        all.push(("Authorization", &key));
        call(SERVE, "POST", path, Body::Json(body), &all).status
    };
    let codex_sub = [
        ("session-id", "x"),
        ("thread-id", "x-sub"),
        ("originator", "codex_exec"),
        ("User-Agent", "codex_exec/0.164.0 (test)"),
    ];
    let claude_sub = [
        ("X-Claude-Code-Session-Id", "x"),
        ("X-Claude-Code-Agent-Id", "x-sub"),
        ("anthropic-version", "2023-06-01"),
        ("User-Agent", "claude-cli/2.1.310 (external, cli)"),
        ("x-app", "cli"),
    ];
    let codex_body = json!({"model": "claude-haiku-5-5", "stream": true,
                            "input": [{"role": "developer", "content": "x"}]});
    let claude_body = json!({"model": "gpt-6.1-sol", "stream": true, "max_tokens": 64, "system": "x",
                             "messages": [{"role": "user", "content": "hi"}]});
    let with_model = |body: &Value, model: &str| {
        let mut b = body.clone();
        b["model"] = json!(model);
        b
    };
    let claude_path = "/anthropic/v1/messages?beta=true";
    c.ok(
        "a Codex sub-agent cannot ask for a Claude model",
        signed("/v1/responses", &codex_body, &codex_sub) == 400,
    );
    c.ok(
        "a Claude Code sub-agent cannot ask for an OpenAI model",
        signed(claude_path, &claude_body, &claude_sub) == 400,
    );
    c.ok(
        "a Codex client cannot use the Claude route, nor the other way round",
        signed(
            claude_path,
            &with_model(&claude_body, "claude-haiku-5-5"),
            &codex_sub,
        ) == 403
            && signed(
                "/v1/responses",
                &with_model(&codex_body, "gpt-6.1-sol"),
                &claude_sub,
            ) == 403,
    );
    c.ok(
        "none of those reached a provider",
        provider.seen().len() == before,
    );
    let log = read(tmp.join("gateway.log"));
    c.ok(
        "no login in the gateway log",
        !owner.keys().any(|l| log.contains(l.as_str())),
    );
    // Every child stops before the folder goes, so none writes into it as it is removed.
    drop(procs);
    drop(tmp);
    c.finish();
}
